//! Test-only, per-manager one-shot seam after source admission. Never compiled
//! into the application. Exercises real offer handlers without scheduling races.
use crate::{api::ApiHandler, content_lightning::Binding, identity::NodeIdentity};
use hyper::{Body, Method, Request};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, OnceLock,
    },
};

type Hook = Box<dyn FnOnce() + Send>;
static HOOKS: OnceLock<Mutex<HashMap<PathBuf, Hook>>> = OnceLock::new();
fn hooks() -> &'static Mutex<HashMap<PathBuf, Hook>> {
    HOOKS.get_or_init(Default::default)
}
pub(crate) struct AdmissionHook {
    root: PathBuf,
    fired: Arc<AtomicBool>,
}
impl AdmissionHook {
    pub(crate) fn fired(&self) -> bool {
        self.fired.load(Ordering::SeqCst)
    }
}
impl Drop for AdmissionHook {
    fn drop(&mut self) {
        hooks().lock().unwrap().remove(&self.root);
    }
}
pub(crate) fn install(root: &Path, callback: impl FnOnce() + Send + 'static) -> AdmissionHook {
    let fired = Arc::new(AtomicBool::new(false));
    let mark = fired.clone();
    assert!(
        hooks()
            .lock()
            .unwrap()
            .insert(
                root.to_owned(),
                Box::new(move || {
                    mark.store(true, Ordering::SeqCst);
                    callback();
                })
            )
            .is_none(),
        "only one admission seam per fixture"
    );
    AdmissionHook {
        root: root.to_owned(),
        fired,
    }
}
pub(super) fn after_admission(root: &Path) {
    let callback = hooks().lock().unwrap().remove(root);
    if let Some(callback) = callback {
        callback();
    }
}

pub(crate) const PUBLIC: &[u8; 32] = &[b'P'; 32];
#[derive(Clone, Copy)]
pub(crate) enum Swap {
    FileBrowserRoot,
    RuntimeAncestor,
}
pub(crate) struct Fixture {
    _temp: tempfile::TempDir,
    pub manager: PathBuf,
    pub runtime: PathBuf,
    pub handler: ApiHandler,
    buyer: NodeIdentity,
    seller: String,
    canary: Vec<u8>,
}
impl Fixture {
    pub(crate) async fn new() -> Self {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let manager = temp.path().join("manager");
        let runtime = temp.path().join("runtime-parent/runtime");
        tokio::fs::create_dir_all(&manager).await.unwrap();
        tokio::fs::set_permissions(&manager, std::fs::Permissions::from_mode(0o700))
            .await
            .unwrap();
        tokio::fs::create_dir_all(runtime.join("filebrowser"))
            .await
            .unwrap();
        tokio::fs::write(runtime.join("filebrowser/node_key"), PUBLIC)
            .await
            .unwrap();
        let buyer = NodeIdentity::load_or_create(&temp.path().join("buyer"))
            .await
            .unwrap();
        let handler = ApiHandler::new(
            crate::config::Config {
                data_dir: manager.clone(),
                runtime_data_dir: Some(runtime.clone()),
                ..crate::config::Config::default()
            },
            Arc::new(crate::state::StateManager::new()),
            Arc::new(crate::monitoring::MetricsStore::new()),
            None,
            None,
        )
        .await
        .unwrap();
        let identity = NodeIdentity::load_existing(&manager.join("identity"))
            .await
            .unwrap();
        let seller = identity.did_key().unwrap();
        // Only a freshly generated fixture identity, never an installed key.
        let canary = tokio::fs::read(manager.join("identity/node_key"))
            .await
            .unwrap();
        assert_eq!(canary.len(), PUBLIC.len());
        assert!(canary != PUBLIC.as_slice());
        tokio::fs::create_dir_all(manager.join("private-ancestor/runtime/filebrowser"))
            .await
            .unwrap();
        tokio::fs::write(
            manager.join("private-ancestor/runtime/filebrowser/node_key"),
            &canary,
        )
        .await
        .unwrap();
        crate::content_server::save_catalog(
            &manager,
            &crate::content_server::ContentCatalog {
                items: vec![crate::content_server::ContentItem {
                    id: "shared".into(),
                    filename: "node_key".into(),
                    mime_type: "application/octet-stream".into(),
                    size_bytes: PUBLIC.len() as u64,
                    description: String::new(),
                    added_at: "now".into(),
                    availability: crate::content_server::Availability::AllPeers,
                    access: crate::content_server::AccessControl::Paid {
                        price_sats: 546,
                        accepted: vec![
                            "cashu".into(),
                            "ecash".into(),
                            "lightning".into(),
                            "onchain".into(),
                        ],
                    },
                }],
            },
        )
        .await
        .unwrap();
        Self {
            _temp: temp,
            manager,
            runtime,
            handler,
            buyer,
            seller,
            canary,
        }
    }

    pub(crate) fn binding(&self) -> Binding {
        Binding {
            id: uuid::Uuid::new_v4().to_string(),
            buyer_did: self.buyer.did_key().unwrap(),
            seller_did: self.seller.clone(),
            content_id: "shared".into(),
            price_sats: 546,
            rental: None,
        }
    }
    pub(crate) fn request(&self, route: &str, body: &impl serde::Serialize) -> Request<Body> {
        let bytes = serde_json::to_vec(body).unwrap();
        let proof = crate::content_auth::sign_request(
            &self.buyer,
            &self.seller,
            &Method::POST,
            route,
            &bytes,
            chrono::Utc::now().timestamp(),
        )
        .unwrap();
        Request::builder()
            .method(Method::POST)
            .uri(route)
            .header(crate::content_auth::REQUEST_HEADER, proof)
            .body(Body::from(bytes))
            .unwrap()
    }
    pub(crate) fn arm_swap(&self, swap: Swap) -> AdmissionHook {
        let (entry, target) = match swap {
            Swap::FileBrowserRoot => (
                self.runtime.join("filebrowser"),
                self.manager.join("identity"),
            ),
            Swap::RuntimeAncestor => (
                self.runtime.parent().unwrap().to_owned(),
                self.manager.join("private-ancestor"),
            ),
        };
        install(&self.manager, move || {
            std::fs::rename(&entry, entry.with_extension("retained")).unwrap();
            std::os::unix::fs::symlink(target, entry).unwrap();
        })
    }
    pub(crate) fn forbid_readmission(&self) -> AdmissionHook {
        install(&self.manager, || {
            panic!("original operation recovery must not readmit source")
        })
    }
    pub(crate) async fn unshare(&self) {
        crate::content_server::save_catalog(
            &self.manager,
            &crate::content_server::ContentCatalog { items: vec![] },
        )
        .await
        .unwrap();
    }
    pub(crate) fn assert_snapshots(&self, sha256: &str, size: u64) {
        assert_retained(&self.manager, sha256, size);
        let versions = std::fs::read_dir(self.manager.join("content-snapshots")).unwrap();
        for version in versions {
            let bytes = std::fs::read(version.unwrap().path().join("media")).unwrap();
            assert_eq!(bytes, PUBLIC.as_slice());
            assert!(bytes != self.canary);
        }
        assert!(!self.runtime.join("content-snapshots").exists());
    }
}
pub(crate) fn assert_retained(manager: &Path, sha256: &str, size: u64) {
    use std::io::Read;
    let mut snapshot =
        crate::content_snapshot::open_matching(manager, "shared", sha256, size).unwrap();
    let mut bytes = Vec::new();
    snapshot.file.read_to_end(&mut bytes).unwrap();
    assert_eq!(bytes, PUBLIC.as_slice());
}
pub(crate) fn public_hash() -> String {
    use sha2::Digest;
    hex::encode(sha2::Sha256::digest(PUBLIC))
}
