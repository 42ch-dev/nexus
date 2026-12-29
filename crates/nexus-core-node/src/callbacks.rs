//! JS provider callback bridge with bounded TSFN admission (architecture §7).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use dashmap::DashMap;
use napi::bindgen_prelude::{Promise, *};
use napi::threadsafe_function::ThreadsafeFunction;
use nexus_contracts::{CoreError, CoreErrorCode, ProviderCall, ProviderEventBatch, ProviderReply};
use nexus_provider_ports::{ProviderPort, ProviderResult};
use tokio::sync::Semaphore;

use super::env_state::EnvState;

const MAX_ACTIVE_PROMISES: usize = 32;

type JsPromiseString = Promise<String>;

/// Wrap a JS callback so the promise it returns stays rooted until settlement.
///
/// napi's `Promise<T>` future holds only the receiver of a oneshot whose sender
/// lives in JS `.then`/`.catch` handlers attached to the returned promise. If
/// the promise itself is not rooted, V8 GC can collect it while pending and
/// drop the sender, surfacing as `oneshot canceled` instead of a real provider
/// result. The wrapper keeps a `napi_ref` until the promise settles through
/// its `.then` handlers, so GC cannot cancel an in-flight callback.
fn root_promise_callback<'a>(
    env: &'a Env,
    name: &str,
    original: Function<'a, String, ObjectRef<false>>,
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
            let held = Mutex::new(Some(root));
            let cleanup = ctx.env.create_function_from_closure::<(), (), _>(
                "nexusPromiseSettled",
                move |cleanup_ctx| {
                    if let Some(root) = held.lock().expect("promise root lock").take() {
                        let _ = root.unref(cleanup_ctx.env);
                    }
                    Ok(())
                },
            )?;
            let cleanup_obj = Object::from_raw(ctx.env.raw(), cleanup.raw());
            let then_fn: Function<'_, FnArgs<(&Object, &Object)>, Object> =
                promise_obj.get_named_property("then")?;
            let _ = then_fn.apply(&promise_obj, FnArgs::from((&cleanup_obj, &cleanup_obj)))?;
            Ok(returned)
        })?;
    // Re-type the wrapper through an object property so the TSFN converts its
    // return value into napi's `Promise<String>` future.
    let mut holder = Object::new(env)?;
    let wrapper_obj = Object::from_raw(env.raw(), wrapper.raw());
    holder.set("w", &wrapper_obj)?;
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
        let call_fn = root_promise_callback(env, "call", call_fn)?;
        let next_fn = root_promise_callback(env, "next", next_fn)?;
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
        Ok(Self {
            state,
            call_tsfn,
            next_tsfn,
            active: Arc::new(Semaphore::new(MAX_ACTIVE_PROMISES)),
            pull_in_flight: DashMap::new(),
        })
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
            return Err(CoreError {
                code: CoreErrorCode::Closing,
                message: "closing".into(),
                details: Default::default(),
                http_status: Some(503),
            });
        }

        let reply = tokio::select! {
            () = close_fut => {
                return Err(CoreError {
                    code: CoreErrorCode::Closing,
                    message: "closing".into(),
                    details: Default::default(),
                    http_status: Some(503),
                });
            }
            result = promise => result.map_err(map_callback_rejection)?,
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
