//! JS provider callback bridge with bounded TSFN admission (architecture §7).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use dashmap::DashMap;
use napi::bindgen_prelude::{Promise, *};
use napi::threadsafe_function::{ThreadsafeFunction, ThreadsafeFunctionCallMode};
use nexus_contracts::{CoreError, CoreErrorCode, ProviderCall, ProviderEventBatch, ProviderReply};
use nexus_provider_ports::{ProviderPort, ProviderResult};
use tokio::sync::Semaphore;

use super::env_state::EnvState;

const MAX_ACTIVE_PROMISES: usize = 32;

type JsPromiseString = Promise<String>;

/// Roots of in-flight JS provider promises, shared between the `.then`
/// settlement cleanup and the close/release path.
struct PromiseRoots {
    next_id: AtomicU64,
    roots: Mutex<HashMap<u64, ObjectRef<false>>>,
}

impl PromiseRoots {
    fn new() -> Self {
        Self {
            next_id: AtomicU64::new(0),
            roots: Mutex::new(HashMap::new()),
        }
    }

    fn insert(&self, id: u64, root: ObjectRef<false>) {
        self.roots
            .lock()
            .expect("promise roots lock")
            .insert(id, root);
    }

    fn take(&self, id: u64) -> Option<ObjectRef<false>> {
        self.roots.lock().expect("promise roots lock").remove(&id)
    }

    fn drain(&self) -> Vec<ObjectRef<false>> {
        self.roots
            .lock()
            .expect("promise roots lock")
            .drain()
            .map(|(_, root)| root)
            .collect()
    }
}

/// Wrap a JS callback so the promise it returns stays rooted until settlement
/// or release on close.
///
/// napi's `Promise<T>` future holds only the receiver of a oneshot whose sender
/// lives in JS `.then`/`.catch` handlers attached to the returned promise. If
/// the promise itself is not rooted, V8 GC can collect it while pending and
/// drop the sender, surfacing as `oneshot canceled` instead of a real provider
/// result. The wrapper keeps a `napi_ref` in the shared registry until the
/// promise settles through its `.then` handlers or the bridge releases roots on
/// close/cancel, so GC cannot cancel an in-flight callback and a never-settling
/// promise cannot retain its root past close.
fn root_promise_callback<'a>(
    env: &'a Env,
    name: &str,
    original: Function<'a, String, ObjectRef<false>>,
    roots: Arc<PromiseRoots>,
) -> Result<Function<'a, String, JsPromiseString>> {
    let original = original.create_ref()?;
    let wrapper: Function<String, ObjectRef<false>> =
        env.create_function_from_closure(name, move |ctx| {
            // TSFN callee-handled convention prepends the node error slot (null).
            let arg: String = ctx.get(1)?;
            let original = original.borrow_back(ctx.env)?;
            let root: ObjectRef<false> = original.call(arg)?;
            let promise_obj = root.get_value(ctx.env)?;
            let returned = promise_obj.create_ref::<false>()?;
            let id = roots.next_id.fetch_add(1, Ordering::Relaxed);
            // Register before attaching `.then` so a synchronously-settling
            // thenable's cleanup can take and unref the root.
            roots.insert(id, root);
            let cleanup_roots = roots.clone();
            let setup = (|| -> Result<()> {
                let cleanup = ctx.env.create_function_from_closure::<(), (), _>(
                    "nexusPromiseSettled",
                    move |cleanup_ctx| {
                        if let Some(root) = cleanup_roots.take(id) {
                            let _ = root.unref(cleanup_ctx.env);
                        }
                        Ok(())
                    },
                )?;
                let cleanup_obj = Object::from_raw(ctx.env.raw(), cleanup.raw());
                let then_fn: Function<'_, FnArgs<(&Object, &Object)>, Object> =
                    promise_obj.get_named_property("then")?;
                let _ = then_fn.apply(promise_obj, FnArgs::from((&cleanup_obj, &cleanup_obj)))?;
                Ok(())
            })();
            if let Err(error) = setup {
                if let Some(root) = roots.take(id) {
                    let _ = root.unref(ctx.env);
                }
                return Err(error);
            }
            Ok(returned)
        })?;
    // Re-type the wrapper through an object property so the TSFN converts its
    // return value into napi's `Promise<String>` future.
    let mut holder = Object::new(env)?;
    let wrapper_obj = Object::from_raw(env.raw(), wrapper.raw());
    holder.set("w", wrapper_obj)?;
    holder
        .get::<Function<'a, String, JsPromiseString>>("w")?
        .ok_or_else(|| Error::from_reason("wrapper missing"))
}

fn map_callback_rejection(err: napi::Error) -> CoreError {
    let reason = if err.reason.is_empty() {
        err.to_string()
    } else {
        err.reason.clone()
    };
    if reason.contains("operation_not_found:") || reason.contains("ProviderNextError") {
        return CoreError {
            code: CoreErrorCode::NotFound,
            message: reason,
            details: Default::default(),
            http_status: Some(404),
        };
    }
    CoreError {
        code: CoreErrorCode::Internal,
        message: format!("callback rejected: {reason}"),
        details: Default::default(),
        http_status: Some(500),
    }
}

pub struct JsProviderBridge {
    state: Arc<EnvState>,
    call_tsfn: ThreadsafeFunction<String, JsPromiseString, String, Status, true, false, 16>,
    next_tsfn: ThreadsafeFunction<String, JsPromiseString, String, Status, true, false, 16>,
    release_tsfn: ThreadsafeFunction<(), (), (), Status, false, false, 1>,
    active: Arc<Semaphore>,
    pull_in_flight: DashMap<String, Arc<AtomicBool>>,
}

impl JsProviderBridge {
    pub fn from_callbacks<'a>(
        env: &'a Env,
        state: Arc<EnvState>,
        callbacks: Object<'a>,
    ) -> Result<Self> {
        let call_fn: Function<String, ObjectRef<false>> = callbacks.get_named_property("call")?;
        let next_fn: Function<String, ObjectRef<false>> = callbacks.get_named_property("next")?;
        let roots = Arc::new(PromiseRoots::new());
        let call_fn = root_promise_callback(env, "call", call_fn, roots.clone())?;
        let next_fn = root_promise_callback(env, "next", next_fn, roots.clone())?;
        let call_tsfn = call_fn
            .build_threadsafe_function()
            .callee_handled::<true>()
            .max_queue_size::<16>()
            .build()?;
        let next_tsfn = next_fn
            .build_threadsafe_function()
            .callee_handled::<true>()
            .max_queue_size::<16>()
            .build()?;
        let release_fn: Function<(), ()> =
            env.create_function_from_closure("nexusReleasePromiseRoots", move |ctx| {
                for root in roots.drain() {
                    let _ = root.unref(ctx.env);
                }
                Ok(())
            })?;
        let release_tsfn = release_fn
            .build_threadsafe_function::<()>()
            .max_queue_size::<1>()
            .build()?;
        Ok(Self {
            state,
            call_tsfn,
            next_tsfn,
            release_tsfn,
            active: Arc::new(Semaphore::new(MAX_ACTIVE_PROMISES)),
            pull_in_flight: DashMap::new(),
        })
    }

    fn release_promise_roots(&self) {
        let _ = self
            .release_tsfn
            .call((), ThreadsafeFunctionCallMode::NonBlocking);
    }

    fn check_admission(&self, payload_len: usize) -> ProviderResult<()> {
        if self.state.is_env_dead() {
            return Err(CoreError {
                code: CoreErrorCode::Closing,
                message: "environment dead".into(),
                details: Default::default(),
                http_status: Some(503),
            });
        }
        if self.state.is_closing() {
            return Err(CoreError {
                code: CoreErrorCode::Closing,
                message: "closing".into(),
                details: Default::default(),
                http_status: Some(503),
            });
        }
        if payload_len > super::env_state::MAX_PENDING_BYTES_TOTAL {
            return Err(CoreError {
                code: CoreErrorCode::InvalidInput,
                message: "input_too_large".into(),
                details: Default::default(),
                http_status: Some(413),
            });
        }
        Ok(())
    }

    async fn invoke_tsfn(
        &self,
        tsfn: &ThreadsafeFunction<String, JsPromiseString, String, Status, true, false, 16>,
        payload: String,
    ) -> ProviderResult<String> {
        self.check_admission(payload.len())?;
        let _budget = self.state.pending_budget.try_charge(payload.len())?;
        let permit = self
            .active
            .clone()
            .try_acquire_owned()
            .map_err(|_| CoreError {
                code: CoreErrorCode::Busy,
                message: "callback admission busy".into(),
                details: Default::default(),
                http_status: Some(503),
            })?;
        let gen_at_enqueue = self.state.generation.load(Ordering::SeqCst);

        let mut close_rx = self.state.close_watch();
        let close_fut = async move {
            let _ = close_rx.wait_for(|closed| *closed).await;
        };
        if self.state.is_closing() {
            return Err(CoreError {
                code: CoreErrorCode::Closing,
                message: "closing".into(),
                details: Default::default(),
                http_status: Some(503),
            });
        }

        let promise = tsfn
            .call_async_catch(Ok(payload))
            .await
            .map_err(|e| CoreError {
                code: CoreErrorCode::Internal,
                message: format!("callback enqueue failed: {e}"),
                details: Default::default(),
                http_status: Some(503),
            })?;

        if self.state.is_closing() {
            self.release_promise_roots();
            return Err(CoreError {
                code: CoreErrorCode::Closing,
                message: "closing".into(),
                details: Default::default(),
                http_status: Some(503),
            });
        }

        let reply = tokio::select! {
            () = close_fut => {
                self.release_promise_roots();
                return Err(CoreError {
                    code: CoreErrorCode::Closing,
                    message: "closing".into(),
                    details: Default::default(),
                    http_status: Some(503),
                });
            }
            result = promise => match result {
                Ok(reply) => reply,
                Err(error) => {
                    if self.state.is_closing() || self.state.is_env_dead() {
                        return Err(CoreError {
                            code: CoreErrorCode::Closing,
                            message: "closing".into(),
                            details: Default::default(),
                            http_status: Some(503),
                        });
                    }
                    return Err(map_callback_rejection(error));
                }
            },
        };

        drop(permit);
        if self.state.generation.load(Ordering::SeqCst) != gen_at_enqueue {
            return Err(CoreError {
                code: CoreErrorCode::Interrupted,
                message: "stale callback generation".into(),
                details: Default::default(),
                http_status: Some(503),
            });
        }
        Ok(reply)
    }
}

#[async_trait]
impl ProviderPort for JsProviderBridge {
    async fn call(&self, request: ProviderCall) -> ProviderResult<ProviderReply> {
        let payload = serde_json::to_string(&request).map_err(|e| CoreError {
            code: CoreErrorCode::Internal,
            message: format!("provider_call_serialize: {e}"),
            details: Default::default(),
            http_status: Some(500),
        })?;
        let raw = self.invoke_tsfn(&self.call_tsfn, payload).await?;
        serde_json::from_str(&raw).map_err(|e| CoreError {
            code: CoreErrorCode::SchemaMismatch,
            message: format!("provider_call_reply: {e}"),
            details: Default::default(),
            http_status: Some(409),
        })
    }

    async fn next(
        &self,
        operation_id: String,
        max_events: u32,
        max_bytes: u32,
    ) -> ProviderResult<ProviderEventBatch> {
        let pull_flag = self
            .pull_in_flight
            .entry(operation_id.clone())
            .or_insert_with(|| Arc::new(AtomicBool::new(false)))
            .clone();
        if pull_flag
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(CoreError {
                code: CoreErrorCode::Busy,
                message: format!("pull already in flight for operation {operation_id}"),
                details: Default::default(),
                http_status: Some(503),
            });
        }
        let payload = serde_json::json!({
            "operation_id": operation_id,
            "max_events": max_events,
            "max_bytes": max_bytes,
        });
        let raw = self.invoke_tsfn(&self.next_tsfn, payload.to_string()).await;
        pull_flag.store(false, Ordering::Release);
        let raw = raw?;
        serde_json::from_str(&raw).map_err(|e| CoreError {
            code: CoreErrorCode::SchemaMismatch,
            message: format!("provider_next_reply: {e}"),
            details: Default::default(),
            http_status: Some(409),
        })
    }
}

pub fn install_js_provider(
    env: &Env,
    state: Arc<EnvState>,
    callbacks: Object,
) -> Result<Arc<dyn ProviderPort>> {
    Ok(Arc::new(JsProviderBridge::from_callbacks(
        env, state, callbacks,
    )?))
}
