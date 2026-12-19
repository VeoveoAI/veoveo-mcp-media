//! Synthetic Embedding contract for Media's hosted mesh tests. These vectors do
//! not represent model inference.
use rmcp::{
    RoleServer,
    model::{Implementation, ServerConfig},
    service::RequestContext,
};
use std::sync::{
    Arc, LazyLock,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use uuid::Uuid;
use veoveo_hub_sdk::{
    docs::ServerDocs,
    hosting::{
        DomainServer, Hosted, RoutePolicy, Routes, ToolError, hub_identity,
        testing::{self, TestMesh},
    },
    server_contract::{McpServerContract, McpServerSetup},
};
use veoveo_mcp_embedding::contract::{
    Device, EffectiveProcessing, EmbedRequest, Embedding, EmbeddingPermission, EmbeddingProvider,
    EmbeddingResult, Execution, FfmpegIdentity, ModelIdentity, RuntimeIdentity, TokenUsage,
};
use veoveo_types::{ResourceScheme, Sha256Digest};

#[derive(Default)]
pub(crate) struct EmbeddingGate {
    hold: AtomicBool,
    entered: tokio::sync::Notify,
    resumed: tokio::sync::Notify,
}
impl EmbeddingGate {
    pub fn hold_next(&self) {
        self.hold.store(true, Ordering::SeqCst);
    }
    pub async fn entered(&self) {
        self.entered.notified().await;
    }
    pub fn release(&self) {
        self.resumed.notify_one();
    }
}

pub(super) fn serve(mesh: &mut TestMesh) -> (Arc<AtomicUsize>, Arc<EmbeddingGate>) {
    let synthetic = Synthetic::default();
    let calls = synthetic.calls.clone();
    let gate = synthetic.gate.clone();
    mesh.register_server(
        veoveo_types::ServerSlug::parse("embedding").unwrap(),
        Synthetic::routes().authorization(),
    );
    mesh.serve(
        testing::for_domain::<Synthetic>()
            .handler(move || Hosted::new(synthetic.clone()))
            .build(),
    );
    (calls, gate)
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, veoveo_types::Vocabulary)]
#[vocabulary(scope)]
pub enum NoScope {}

/// Synthetic constant vectors isolate the shared lexical ranking and caller checks.
#[derive(Clone, Default)]
pub(super) struct Synthetic {
    pub calls: Arc<AtomicUsize>,
    gate: Arc<EmbeddingGate>,
}

pub(super) struct SyntheticContract;
impl McpServerContract for SyntheticContract {
    type Server = Synthetic;
    type Provider = EmbeddingProvider;
    type Scope = NoScope;
    fn scheme() -> ResourceScheme {
        ResourceScheme::parse("embedding").unwrap()
    }
    fn scopes() -> &'static [NoScope] {
        &[]
    }
    fn documents() -> &'static ServerDocs {
        static DOCS: LazyLock<ServerDocs> = LazyLock::new(|| {
            ServerDocs::new(veoveo_types::ServerSlug::parse("embedding").unwrap())
                .with_doc("agents", "Agents", "# Synthetic Embedding")
                .with_doc("design", "Design", "# Synthetic tests only")
        });
        &DOCS
    }
    fn server_config() -> ServerConfig {
        let mut config = ServerConfig::default();
        config.server_info = Implementation::new("embedding", "1");
        config
    }
}

static SYNTHETIC_ROUTES: LazyLock<Routes<Synthetic>> = LazyLock::new(|| {
    Routes::builder(RoutePolicy::Authenticated)
        .tool::<EmbedRequest, _, _>(
            "Synthetic embeddings",
            RoutePolicy::permission(EmbeddingPermission::EmbeddingsCreate).unwrap(),
            |domain: Synthetic, request, context| async move { domain.embed(request, context).await },
        )
        .build()
});

impl DomainServer for Synthetic {
    type Contract = SyntheticContract;
    fn setup() -> &'static McpServerSetup<SyntheticContract> {
        static SETUP: LazyLock<McpServerSetup<SyntheticContract>> =
            LazyLock::new(|| McpServerSetup::new().unwrap());
        &SETUP
    }
    fn routes() -> &'static Routes<Self> {
        &SYNTHETIC_ROUTES
    }
}

impl Synthetic {
    async fn embed(
        self,
        request: EmbedRequest,
        context: RequestContext<RoleServer>,
    ) -> Result<EmbeddingResult, ToolError> {
        hub_identity(&context)?;
        self.calls.fetch_add(1, Ordering::Relaxed);
        if self.gate.hold.swap(false, Ordering::SeqCst) {
            self.gate.entered.notify_one();
            self.gate.resumed.notified().await;
        }
        let items: Vec<_> = request
            .items
            .iter()
            .enumerate()
            .map(|(index, _)| {
                let mut vector = vec![0.0_f32; usize::from(request.dimensions)];
                vector[0] = 1.0;
                Embedding {
                    index,
                    vector,
                    token_count: 1,
                    media: vec![],
                }
            })
            .collect();
        let tokens = items.len() as u64;
        Ok(EmbeddingResult {
            request_id: Uuid::now_v7(),
            model: ModelIdentity {
                id: "synthetic/constant".into(),
                revision: "1".into(),
            },
            processing_id: Sha256Digest::from_bytes([0; 32]),
            dimensions: request.dimensions,
            normalized: false,
            execution: Execution {
                device: Device::Mps,
                dtype: "float32".into(),
            },
            runtime: RuntimeIdentity {
                package: "synthetic".into(),
                version: "0".into(),
                source_revision: "synthetic".into(),
                python: "none".into(),
                sentence_transformers: "none".into(),
                transformers: "none".into(),
                torch: "none".into(),
                torchvision: "none".into(),
                pillow: "none".into(),
                torchcodec: "none".into(),
                ffmpeg: FfmpegIdentity {
                    version: "none".into(),
                    libavfilter: [0; 3],
                    libavutil: [0; 3],
                    libavcodec: [0; 3],
                    libavformat: [0; 3],
                },
            },
            processing: EffectiveProcessing {
                prompt_name: request.prompt_name,
                prompt_sha256: Sha256Digest::from_bytes([0; 32]),
                preprocessing: request.preprocessing.effective(),
            },
            items,
            usage: TokenUsage {
                input_tokens: tokens,
            },
        })
    }
}
