//! Readiness bridge between `nexus-embedding` contracts and `mindcore` SPI/storage types.
//!
//! No OSS embedding execution exists here: [`ProviderEmbedderBridge`] only forwards
//! calls to a caller-supplied [`nexus_embedding::EmbeddingProvider`], and refuses
//! unconfigured identities (including [`nexus_embedding::NoEmbeddings`]) fail-closed.

use std::sync::Arc;

use async_trait::async_trait;
use mindcore_spi::{ChannelReadiness, Embedder, RetrievalReadiness, SpiError};
use mindcore_sqlite::vectors;
use nexus_embedding::{
    verify_stamp, verify_vector_dimensions, EmbeddingError, EmbeddingIdentity, EmbeddingProvider,
    IndexVerdict, PopulateStamp,
};
use spoke_operations::{spoke_reject, SpokeRejectCode, SpokeResult};

/// Convert a configured [`nexus_embedding::EmbeddingIdentity`] into its
/// [`mindcore_spi::EmbeddingIdentity`] counterpart. Returns `None` when the
/// identity is unconfigured (e.g. [`nexus_embedding::NoEmbeddings`]).
#[must_use]
pub fn to_mindcore_identity(
    identity: &EmbeddingIdentity,
) -> Option<mindcore_spi::EmbeddingIdentity> {
    if !identity.is_configured() {
        return None;
    }
    Some(mindcore_spi::EmbeddingIdentity {
        provider_id: identity.provider_id.clone(),
        model_id: identity.model_id.clone(),
        model_version: identity.model_version.clone(),
        dim: identity.dim,
    })
}

/// Convert a [`mindcore_spi::EmbeddingIdentity`] into its
/// [`nexus_embedding::EmbeddingIdentity`] counterpart.
#[must_use]
pub fn from_mindcore_identity(identity: &mindcore_spi::EmbeddingIdentity) -> EmbeddingIdentity {
    EmbeddingIdentity {
        provider_id: identity.provider_id.clone(),
        model_id: identity.model_id.clone(),
        model_version: identity.model_version.clone(),
        dim: identity.dim,
    }
}

/// Compute the `mindcore_sqlite::vectors::identity_hash` for a configured
/// [`nexus_embedding::EmbeddingIdentity`], refusing unconfigured identities.
#[must_use]
pub fn mindcore_identity_hash(identity: &EmbeddingIdentity) -> SpokeResult<String> {
    if !identity.is_configured() {
        return spoke_reject(
            SpokeRejectCode::InvalidInput,
            "embedding identity is not configured",
            None,
        );
    }
    vectors::identity_hash(
        &identity.provider_id,
        &identity.model_id,
        &identity.model_version,
        identity.dim,
    )
}

/// Map a fail-closed [`IndexVerdict`] into [`RetrievalReadiness`].
///
/// The vector channel is [`ChannelReadiness::Served`] **only** when `verdict`
/// is [`IndexVerdict::Usable`].
#[must_use]
pub const fn retrieval_readiness_from_verdict(
    verdict: &IndexVerdict,
    lexical_served: bool,
    truncated: usize,
) -> RetrievalReadiness {
    RetrievalReadiness {
        lexical: if lexical_served {
            ChannelReadiness::Served
        } else {
            ChannelReadiness::Unavailable
        },
        vector: if matches!(verdict, IndexVerdict::Usable) {
            ChannelReadiness::Served
        } else {
            ChannelReadiness::Unavailable
        },
        truncated,
    }
}

/// Verify `stamp` against `provider.configured_identity()` and return both the
/// raw [`IndexVerdict`] and the mapped [`RetrievalReadiness`].
#[must_use]
pub fn retrieval_readiness_for_provider(
    provider: &dyn EmbeddingProvider,
    stamp: Option<&PopulateStamp>,
    lexical_served: bool,
    truncated: usize,
) -> (IndexVerdict, RetrievalReadiness) {
    let verdict = verify_stamp(provider.configured_identity(), stamp);
    let readiness = retrieval_readiness_from_verdict(&verdict, lexical_served, truncated);
    (verdict, readiness)
}

/// Adapter exposing a [`nexus_embedding::EmbeddingProvider`] as a
/// [`mindcore_spi::Embedder`] with fail-closed identity and dimension checks.
pub struct ProviderEmbedderBridge<P: EmbeddingProvider + ?Sized> {
    provider: Arc<P>,
    identity: Option<mindcore_spi::EmbeddingIdentity>,
}

impl<P: EmbeddingProvider + ?Sized> ProviderEmbedderBridge<P> {
    /// Wrap `provider`, freezing its configured `mindcore_spi` identity at
    /// construction time (`None` when unconfigured).
    #[must_use]
    pub fn new(provider: Arc<P>) -> Self {
        let identity = provider
            .configured_identity()
            .and_then(to_mindcore_identity);
        Self { provider, identity }
    }
}

#[async_trait]
impl<P: EmbeddingProvider + ?Sized> Embedder for ProviderEmbedderBridge<P> {
    fn identity(&self) -> Option<&mindcore_spi::EmbeddingIdentity> {
        self.identity.as_ref()
    }

    async fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, SpiError> {
        if self.identity.is_none() {
            return Err(SpiError::EmbeddingsUnavailable);
        }
        let vectors = self.provider.embed(texts).await.map_err(|err| match err {
            EmbeddingError::Unavailable => SpiError::EmbeddingsUnavailable,
        })?;
        if vectors.len() != texts.len() {
            return Err(SpiError::EmbeddingFailed(format!(
                "provider returned {} vectors for {} inputs",
                vectors.len(),
                texts.len()
            )));
        }
        let expected = self
            .provider
            .configured_identity()
            .ok_or(SpiError::EmbeddingsUnavailable)?;
        let verdict = verify_vector_dimensions(expected, &vectors);
        if verdict != IndexVerdict::Usable {
            return Err(SpiError::EmbeddingFailed(format!(
                "provider returned vectors with invalid dimensions: {verdict:?}"
            )));
        }
        Ok(vectors)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nexus_embedding::{IdentityComponent, IdentityMismatch, NoEmbeddings, RebuildReason};

    fn sample_identity() -> EmbeddingIdentity {
        EmbeddingIdentity {
            provider_id: "nexus-platform".to_owned(),
            model_id: "lore-embed".to_owned(),
            model_version: "weights-2".to_owned(),
            dim: 3,
        }
    }

    struct StubProvider {
        identity: EmbeddingIdentity,
        vectors: Vec<Vec<f32>>,
    }

    #[async_trait]
    impl EmbeddingProvider for StubProvider {
        fn identity(&self) -> &EmbeddingIdentity {
            &self.identity
        }

        async fn embed(&self, _texts: &[String]) -> Result<Vec<Vec<f32>>, EmbeddingError> {
            Ok(self.vectors.clone())
        }
    }

    #[test]
    fn identity_round_trip_and_unconfigured_rejection() {
        let id = sample_identity();
        let mc = to_mindcore_identity(&id).expect("configured identity converts");
        assert_eq!(from_mindcore_identity(&mc), id);
        let hash = match mindcore_identity_hash(&id) {
            SpokeResult::Ok(hash) => hash,
            SpokeResult::Reject(reject) => panic!("expected hash, got {reject:?}"),
        };
        assert_eq!(hash.len(), 64);

        let no_embed = NoEmbeddings;
        assert!(to_mindcore_identity(no_embed.identity()).is_none());
        let rejected = mindcore_identity_hash(no_embed.identity());
        assert!(matches!(
            rejected,
            SpokeResult::Reject(r) if r.code == SpokeRejectCode::InvalidInput
        ));
    }

    #[test]
    fn readiness_maps_verdicts_fail_closed() {
        let expected = sample_identity();
        let provider = StubProvider {
            identity: expected.clone(),
            vectors: vec![],
        };

        // NoEmbeddings is always Unavailable even with a complete stamp.
        let complete = PopulateStamp {
            identity: expected.clone(),
            scope_complete: true,
        };
        let (verdict, readiness) =
            retrieval_readiness_for_provider(&NoEmbeddings, Some(&complete), true, 2);
        assert_eq!(verdict, IndexVerdict::Unavailable);
        assert_eq!(readiness.lexical, ChannelReadiness::Served);
        assert_eq!(readiness.vector, ChannelReadiness::Unavailable);
        assert_eq!(readiness.truncated, 2);

        // Matching complete stamp -> vector Served.
        let (verdict, readiness) =
            retrieval_readiness_for_provider(&provider, Some(&complete), true, 0);
        assert_eq!(verdict, IndexVerdict::Usable);
        assert_eq!(readiness.lexical, ChannelReadiness::Served);
        assert_eq!(readiness.vector, ChannelReadiness::Served);
        assert_eq!(readiness.truncated, 0);

        // Incomplete scope -> vector Unavailable.
        let incomplete = PopulateStamp {
            identity: expected.clone(),
            scope_complete: false,
        };
        let (verdict, readiness) =
            retrieval_readiness_for_provider(&provider, Some(&incomplete), false, 1);
        assert_eq!(
            verdict,
            IndexVerdict::RebuildRequired(RebuildReason::IncompleteScope)
        );
        assert_eq!(readiness.lexical, ChannelReadiness::Unavailable);
        assert_eq!(readiness.vector, ChannelReadiness::Unavailable);
        assert_eq!(readiness.truncated, 1);

        // Identity mismatch -> vector Unavailable.
        let mismatch = PopulateStamp {
            identity: EmbeddingIdentity {
                model_version: "weights-3".to_owned(),
                ..expected
            },
            scope_complete: true,
        };
        let (verdict, readiness) =
            retrieval_readiness_for_provider(&provider, Some(&mismatch), true, 0);
        assert_eq!(
            verdict,
            IndexVerdict::RebuildRequired(RebuildReason::IdentityMismatch(IdentityMismatch {
                changed: vec![IdentityComponent::ModelVersion],
            }))
        );
        assert_eq!(readiness.vector, ChannelReadiness::Unavailable);
    }

    #[tokio::test]
    async fn bridge_refuses_no_embeddings_and_validates_output_shape() {
        let no_embed = ProviderEmbedderBridge::new(Arc::new(NoEmbeddings));
        assert!(no_embed.identity().is_none());
        assert_eq!(
            no_embed.embed_batch(&["hello".to_owned()]).await,
            Err(SpiError::EmbeddingsUnavailable)
        );

        let good = ProviderEmbedderBridge::new(Arc::new(StubProvider {
            identity: sample_identity(),
            vectors: vec![vec![1.0, 2.0, 3.0]],
        }));
        assert!(good.identity().is_some());
        assert_eq!(
            good.embed_batch(&["hello".to_owned()]).await,
            Ok(vec![vec![1.0, 2.0, 3.0]])
        );

        let bad_dim = ProviderEmbedderBridge::new(Arc::new(StubProvider {
            identity: sample_identity(),
            vectors: vec![vec![1.0, 2.0]],
        }));
        assert!(matches!(
            bad_dim.embed_batch(&["hello".to_owned()]).await,
            Err(SpiError::EmbeddingFailed(_))
        ));

        let bad_count = ProviderEmbedderBridge::new(Arc::new(StubProvider {
            identity: sample_identity(),
            vectors: vec![],
        }));
        assert!(matches!(
            bad_count.embed_batch(&["hello".to_owned()]).await,
            Err(SpiError::EmbeddingFailed(_))
        ));
    }
}
