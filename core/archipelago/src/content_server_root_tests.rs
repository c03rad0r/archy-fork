use super::*;
use std::os::unix::fs::{symlink, PermissionsExt};

const CANARY: &[u8] = b"private-manager-key-must-never-be-served";

async fn fixture(filename: &str) -> (tempfile::TempDir, PathBuf, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let manager = temp.path().join("manager");
    let runtime = temp.path().join("runtime");
    fs::create_dir_all(manager.join("identity")).await.unwrap();
    fs::write(manager.join("identity/node_key"), CANARY)
        .await
        .unwrap();
    fs::set_permissions(&manager, std::fs::Permissions::from_mode(0o700))
        .await
        .unwrap();
    fs::set_permissions(
        manager.join("identity"),
        std::fs::Permissions::from_mode(0o700),
    )
    .await
    .unwrap();
    fs::set_permissions(
        manager.join("identity/node_key"),
        std::fs::Permissions::from_mode(0o600),
    )
    .await
    .unwrap();
    fs::create_dir_all(runtime.join("filebrowser"))
        .await
        .unwrap();
    save_catalog(
        &manager,
        &ContentCatalog {
            items: vec![ContentItem {
                id: "shared".into(),
                filename: filename.into(),
                mime_type: "text/plain".into(),
                size_bytes: 6,
                description: String::new(),
                access: AccessControl::Free,
                availability: Availability::AllPeers,
                added_at: "now".into(),
            }],
        },
    )
    .await
    .unwrap();
    (temp, manager, runtime)
}

async fn download(manager: &Path, runtime: &Path) -> ServeResult {
    serve_content_with_runtime(manager, runtime, "shared", None, None, None, None, false)
        .await
        .unwrap()
}

async fn assert_refused(manager: &Path, runtime: &Path) {
    assert!(matches!(
        download(manager, runtime).await,
        ServeResult::Unavailable
    ));
    assert!(matches!(
        serve_content_preview_with_runtime(manager, runtime, "shared")
            .await
            .unwrap(),
        PreviewResult::PreviewUnavailable
    ));
    let item = load_catalog(manager).await.unwrap().items.remove(0);
    assert!(
        ensure_payment_source_available_with_runtime(manager, runtime, &item)
            .await
            .is_err()
    );
    assert_eq!(
        fs::read(manager.join("identity/node_key")).await.unwrap(),
        CANARY
    );
    assert_eq!(load_catalog(manager).await.unwrap().items.len(), 1);
}

#[tokio::test]
async fn published_runtime_leaf_symlink_cannot_disclose_manager_canary() {
    let (_temp, manager, runtime) = fixture("public.txt").await;
    let path = runtime.join("filebrowser/public.txt");
    fs::write(&path, b"public").await.unwrap();
    assert!(
        matches!(download(&manager, &runtime).await, ServeResult::Ok(bytes, _) if bytes == b"public")
    );
    assert!(
        matches!(serve_content_preview_with_runtime(&manager, &runtime, "shared").await.unwrap(),
        PreviewResult::FullContent(bytes, _) if bytes == b"public")
    );
    fs::remove_file(&path).await.unwrap();
    symlink(manager.join("identity/node_key"), &path).unwrap();
    assert_refused(&manager, &runtime).await;
    // Paid image/audio previews must use the same admitted descriptor boundary.
    for mime in ["image/png", "video/mp4", "audio/mpeg"] {
        let mut catalog = load_catalog(&manager).await.unwrap();
        catalog.items[0].mime_type = mime.into();
        catalog.items[0].access = AccessControl::Paid {
            price_sats: 10,
            accepted: vec![],
        };
        save_catalog(&manager, &catalog).await.unwrap();
        assert!(matches!(
            serve_content_preview_with_runtime(&manager, &runtime, "shared")
                .await
                .unwrap(),
            PreviewResult::PreviewUnavailable
        ));
        let result = serve_content_with_runtime_verifier(
            &manager,
            &runtime,
            "shared",
            Some("cashu-test"),
            None,
            None,
            None,
            false,
            |_, _| async { panic!("refused source reached payment") },
        )
        .await
        .unwrap();
        assert!(matches!(result, ServeResult::Unavailable));
    }
}

#[tokio::test]
async fn runtime_ancestor_and_source_root_symlinks_are_refused() {
    let (_temp, manager, runtime) = fixture("folder/node_key").await;
    symlink(manager.join("identity"), runtime.join("filebrowser/folder")).unwrap();
    assert_refused(&manager, &runtime).await;

    let (_temp, manager, runtime) = fixture("node_key").await;
    fs::remove_dir(runtime.join("filebrowser")).await.unwrap();
    symlink(manager.join("identity"), runtime.join("filebrowser")).unwrap();
    assert_refused(&manager, &runtime).await;

    let (_temp, manager, runtime) = fixture("node_key").await;
    fs::rename(&runtime, runtime.with_extension("retained"))
        .await
        .unwrap();
    symlink(&manager, &runtime).unwrap();
    assert_refused(&manager, &runtime).await;
}

#[tokio::test]
async fn admitted_descriptor_survives_leaf_and_root_replacement_before_read() {
    for replace_root in [false, true] {
        let (_temp, manager, runtime) = fixture("public.txt").await;
        let source = runtime.join("filebrowser/public.txt");
        fs::write(&source, b"public").await.unwrap();
        // The injected boundary is after actual source admission, before any
        // content preparation. Reopening the pathname here would read CANARY.
        let result = serve_content_with_roots(
            &manager,
            &runtime,
            "shared",
            None,
            None,
            None,
            None,
            false,
            |file, range, mime| {
                let manager = manager.as_path();
                let runtime = runtime.as_path();
                let source = source.as_path();
                async move {
                    if replace_root {
                        fs::rename(runtime.join("filebrowser"), runtime.join("retained"))
                            .await
                            .unwrap();
                        fs::write(manager.join("identity/public.txt"), CANARY)
                            .await
                            .unwrap();
                        symlink(manager.join("identity"), runtime.join("filebrowser")).unwrap();
                    } else {
                        fs::rename(&source, runtime.join("retained-file"))
                            .await
                            .unwrap();
                        symlink(manager.join("identity/node_key"), &source).unwrap();
                    }
                    prepare_content_mode(manager, file, range, mime, false).await
                }
            },
            |_, _| async { panic!("free file reached payment") },
        )
        .await
        .unwrap();
        assert!(matches!(result, ServeResult::Ok(bytes, _) if bytes == b"public"));
        assert_refused(&manager, &runtime).await;
    }
}

#[tokio::test]
async fn pinned_source_directory_survives_replacement_before_relative_open() {
    let (_temp, manager, runtime) = fixture("public.txt").await;
    fs::write(runtime.join("filebrowser/public.txt"), b"public")
        .await
        .unwrap();
    let root = open_source_root(&runtime.join("filebrowser")).unwrap();
    fs::rename(runtime.join("filebrowser"), runtime.join("retained"))
        .await
        .unwrap();
    fs::write(manager.join("identity/public.txt"), CANARY)
        .await
        .unwrap();
    symlink(manager.join("identity"), runtime.join("filebrowser")).unwrap();
    let file = crate::media_registration::open_cloud_file(&root, Path::new("public.txt")).unwrap();
    let result = prepare_content_mode(
        &manager,
        fs::File::from_std(file),
        None,
        "text/plain".into(),
        false,
    )
    .await
    .unwrap();
    assert!(matches!(result, ServeResult::Ok(bytes, _) if bytes == b"public"));
    assert_refused(&manager, &runtime).await;
}

#[tokio::test]
async fn large_paid_snapshots_use_manager_staging_for_both_source_classes() {
    for manager_source in [false, true] {
        let (_temp, manager, runtime) = fixture("public.txt").await;
        let bytes = vec![0x6d; 2 * 1024 * 1024];
        let source = if manager_source {
            fs::create_dir_all(manager.join(CONTENT_DIR)).await.unwrap();
            manager.join(CONTENT_DIR).join("public.txt")
        } else {
            runtime.join("filebrowser/public.txt")
        };
        fs::write(&source, &bytes).await.unwrap();
        // A regular file deliberately makes runtime staging impossible even
        // when the isolated tests run as root; chmod alone would not do that.
        fs::write(runtime.join("content-staging"), b"runtime-owned sentinel")
            .await
            .unwrap();
        let mut catalog = load_catalog(&manager).await.unwrap();
        catalog.items[0].size_bytes = bytes.len() as u64;
        catalog.items[0].access = AccessControl::Paid {
            price_sats: 10,
            accepted: vec!["ecash".into()],
        };
        save_catalog(&manager, &catalog).await.unwrap();
        let result = serve_content_with_runtime_verifier(
            &manager,
            &runtime,
            "shared",
            Some("cashu-test"),
            None,
            None,
            None,
            false,
            |_, amount| {
                assert_eq!(amount, 10);
                let manager = manager.as_path();
                let source = source.as_path();
                async move {
                    assert!(manager.join("content-staging").is_dir());
                    assert_eq!(
                        std::fs::read_dir(manager.join("content-staging"))
                            .unwrap()
                            .count(),
                        0
                    );
                    fs::write(&source, CANARY).await.unwrap();
                    true
                }
            },
        )
        .await
        .unwrap();
        let ServeResult::Stream(prepared) = result else {
            panic!("expected private snapshot stream")
        };
        let response = prepared.into_response().unwrap();
        assert_eq!(
            hyper::body::to_bytes(response.into_body())
                .await
                .unwrap()
                .as_ref(),
            bytes.as_slice()
        );
        assert_eq!(
            fs::read(runtime.join("content-staging")).await.unwrap(),
            b"runtime-owned sentinel"
        );
    }
}
