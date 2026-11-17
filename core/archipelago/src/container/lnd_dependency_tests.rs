#[test]
fn lnd_dependency_admits_imported_artifact_not_tag_or_preexport_digest() {
    let imported = match std::env::consts::ARCH {
        "x86_64" => "source.archipelago-foundation.org/chaum/lnd-tor@sha256:f939e2e18f44fbcd547102e349e575ca70cb8de53716719e7e464ebb774e3904",
        "aarch64" => "source.archipelago-foundation.org/lfg2025/lnd-tor@sha256:516de7c9c85e839cd845439b67addf3ec0a8d79d7bd0943aeb0cc7a0f349d1a5",
        other => panic!("test requires a qualified target, got {other}"),
    };
    assert_eq!(
        lnd_dependency::qualified_image(&pull_manifest("lnd-tor", imported)).unwrap(),
        imported
    );
    for unqualified in [
        "source.archipelago-foundation.org/chaum/lnd-tor:uat-20261101",
        "source.archipelago-foundation.org/chaum/lnd-tor@sha256:72812ed85cda537953ba3020ce532ff17ce84b3e4c03f6c0eb2decc4c3f933be",
        "source.archipelago-foundation.org/lfg2025/lnd-tor@sha256:f939e2e18f44fbcd547102e349e575ca70cb8de53716719e7e464ebb774e3904",
        "docker.io/library/lnd-tor@sha256:f939e2e18f44fbcd547102e349e575ca70cb8de53716719e7e464ebb774e3904",
    ] {
        assert!(lnd_dependency::qualified_image(&pull_manifest("lnd-tor", unqualified)).is_err());
    }
}

async fn lnd_dependency_fixture() -> (Arc<MockRuntime>, ProdContainerOrchestrator) {
    let rt = Arc::new(MockRuntime::default());
    let orch = orch_with(rt.clone()).await;
    let parent = AppManifest::parse("app:\n  id: lnd\n  name: LND\n  version: 1.0.0\n  container:\n    image: docker.io/library/alpine:3.22\n    network: archy-net\n  dependencies:\n    - app_id: lnd-tor\n      version: '>=1.0.0'\n").unwrap();
    orch.insert_manifest_for_test(parent, PathBuf::from("/synthetic"))
        .await;
    orch.insert_manifest_for_test(
        pull_manifest(
            "lnd-tor",
            "source.archipelago-foundation.org/chaum/lnd-tor:1.0.0",
        ),
        PathBuf::from("/synthetic"),
    )
    .await;
    (rt, orch)
}

fn assert_lnd_dependency_read_only(rt: &MockRuntime) {
    assert!(
        rt.calls()
            .iter()
            .all(|c| c == "list_containers" || c.starts_with("get_container_status:")),
        "{:?}",
        rt.calls()
    );
}

#[tokio::test]
async fn lnd_dependency_absent_stopped_paused_parent_never_acquires() {
    let _test_lease = crate::app_ops::LND_TEST_LEASE.lock().await;
    for state in [
        None,
        Some(ContainerState::Stopped),
        Some(ContainerState::Paused),
        Some(ContainerState::Created),
    ] {
        let (rt, orch) = lnd_dependency_fixture().await;
        if let Some(state) = state {
            rt.set_state("lnd", state);
        }
        let parent = orch.loaded("lnd").await.unwrap();
        let action = orch
            .ensure_running_with_mode(&parent, ReconcileMode::ExistingOnly)
            .await
            .unwrap();
        assert!(
            matches!(action, ReconcileAction::Left(ref reason) if reason == "lnd-parent-not-running")
        );
        assert_lnd_dependency_read_only(&rt);
        assert!(!orch.data_dir.join("installed-apps.json").exists());
    }
}

#[tokio::test]
async fn lnd_dependency_sidecar_observation_never_resurrects_or_repairs() {
    let _test_lease = crate::app_ops::LND_TEST_LEASE.lock().await;
    for state in [
        None,
        Some(ContainerState::Stopped),
        Some(ContainerState::Paused),
        Some(ContainerState::Created),
        Some(ContainerState::Running),
    ] {
        let (rt, orch) = lnd_dependency_fixture().await;
        rt.set_state("lnd", ContainerState::Running);
        if let Some(state) = state {
            rt.set_state("lnd-tor", state);
        }
        let dep = orch.loaded("lnd-tor").await.unwrap();
        for _ in 0..2 {
            orch.ensure_running_with_mode(&dep, ReconcileMode::ExistingOnly)
                .await
                .unwrap();
        }
        assert_lnd_dependency_read_only(&rt);
        assert!(!orch.data_dir.join("installed-apps.json").exists());
    }
}

#[tokio::test]
async fn lnd_dependency_running_parent_preserves_sidecar_stop_and_pause() {
    let _test_lease = crate::app_ops::LND_TEST_LEASE.lock().await;
    for state in [
        ContainerState::Stopped,
        ContainerState::Paused,
        ContainerState::Unknown("removing".into()),
    ] {
        let (rt, orch) = lnd_dependency_fixture().await;
        rt.set_state("lnd", ContainerState::Running);
        rt.set_state("lnd-tor", state.clone());
        let parent = orch.loaded("lnd").await.unwrap();
        let error = orch
            .ensure_running_with_mode(&parent, ReconcileMode::ExistingOnly)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("preserving dependency state"));
        assert_eq!(rt.containers.lock().unwrap().get("lnd-tor"), Some(&state));
        assert_lnd_dependency_read_only(&rt);
    }
}

#[tokio::test]
async fn lnd_dependency_unqualified_tag_never_pulls_or_records_install() {
    let _test_lease = crate::app_ops::LND_TEST_LEASE.lock().await;
    let units = tempfile::tempdir().unwrap();
    quadlet::TEST_UNIT_DIR
        .scope(units.path().to_owned(), async {
            let (rt, orch) = lnd_dependency_fixture().await;
            rt.set_state("lnd", ContainerState::Running);
            let parent = orch.loaded("lnd").await.unwrap();
            for _ in 0..2 {
                assert!(orch
                    .ensure_running_with_mode(&parent, ReconcileMode::ExistingOnly)
                    .await
                    .unwrap_err()
                    .to_string()
                    .contains("qualification"));
            }
            for id in ["lnd", "lnd-tor"] {
                assert!(orch
                    .install(id)
                    .await
                    .unwrap_err()
                    .to_string()
                    .contains("qualification"));
            }
            assert_lnd_dependency_read_only(&rt);
            assert!(!orch.data_dir.join("installed-apps.json").exists());
        })
        .await;
}

#[tokio::test]
async fn lnd_dependency_strict_intent_preserves_markers_and_wallet() {
    let _test_lease = crate::app_ops::LND_TEST_LEASE.lock().await;
    for id in ["lnd", "lnd-tor"] {
        for marker in ["user-stopped.json", "user-uninstalled.json"] {
            for bytes in [format!("[\"{id}\"]"), "not-json".into()] {
                let (rt, orch) = lnd_dependency_fixture().await;
                rt.set_state("lnd", ContainerState::Running);
                let path = orch.data_dir.join(marker);
                tokio::fs::write(&path, &bytes).await.unwrap();
                let wallet = orch.data_dir.join("wallet-canary");
                tokio::fs::write(&wallet, b"retained-wallet").await.unwrap();
                let parent = orch.loaded("lnd").await.unwrap();
                let result = orch
                    .ensure_running_with_mode(&parent, ReconcileMode::ExistingOnly)
                    .await;
                assert!(result.is_err() || matches!(result, Ok(ReconcileAction::Left(_))));
                assert_eq!(tokio::fs::read_to_string(path).await.unwrap(), bytes);
                assert_eq!(tokio::fs::read(wallet).await.unwrap(), b"retained-wallet");
                assert_lnd_dependency_read_only(&rt);
            }
        }
    }
}

#[tokio::test]
async fn lnd_dependency_existing_unit_and_disabled_dependency_are_preserved() {
    let _test_lease = crate::app_ops::LND_TEST_LEASE.lock().await;
    let units = tempfile::tempdir().unwrap();
    quadlet::TEST_UNIT_DIR
        .scope(units.path().to_owned(), async {
            let (rt, orch) = lnd_dependency_fixture().await;
            rt.set_state("lnd", ContainerState::Running);
            let unit = units.path().join("lnd-tor.container");
            tokio::fs::write(&unit, "[Container]\nImage=retained\n")
                .await
                .unwrap();
            let parent = orch.loaded("lnd").await.unwrap();
            assert!(orch
                .ensure_running_with_mode(&parent, ReconcileMode::ExistingOnly)
                .await
                .unwrap_err()
                .to_string()
                .contains("saved unit"));
            orch.state.write().await.disabled.insert("lnd-tor".into());
            assert!(orch
                .ensure_running_with_mode(&parent, ReconcileMode::ExistingOnly)
                .await
                .unwrap_err()
                .to_string()
                .contains("lifecycle intent"));
            assert_eq!(
                tokio::fs::read_to_string(unit).await.unwrap(),
                "[Container]\nImage=retained\n"
            );
            assert_lnd_dependency_read_only(&rt);
        })
        .await;
}

#[tokio::test]
async fn lnd_dependency_rootless_invalid_ownership_and_path_preserve_data() {
    let _test_lease = crate::app_ops::LND_TEST_LEASE.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let wallet = dir.path().join("wallet.db");
    tokio::fs::write(&wallet, b"existing-wallet").await.unwrap();
    for owner in ["100998:100998", "bad", "1:+2"] {
        assert!(
            chown_for_container_in_mode(owner, wallet.to_str().unwrap(), true)
                .await
                .is_err()
        );
    }
    let traversal = dir.path().join("../unadmitted-runtime-dir");
    assert!(create_dir_all_in_mode(&traversal, true).await.is_err());
    assert!(
        chown_for_container_in_mode("999:999", traversal.to_str().unwrap(), true)
            .await
            .is_err()
    );
    assert_eq!(tokio::fs::read(wallet).await.unwrap(), b"existing-wallet");
}

#[tokio::test]
async fn lnd_dependency_inventory_failure_is_not_absence() {
    let _test_lease = crate::app_ops::LND_TEST_LEASE.lock().await;
    let (rt, orch) = lnd_dependency_fixture().await;
    *rt.fail_list.lock().unwrap() = Some("runtime unavailable".into());
    for id in ["lnd", "lnd-tor"] {
        let lm = orch.loaded(id).await.unwrap();
        assert!(orch
            .ensure_running_with_mode(&lm, ReconcileMode::ExistingOnly)
            .await
            .unwrap_err()
            .to_string()
            .contains("runtime unavailable"));
    }
    assert_lnd_dependency_read_only(&rt);
}

#[tokio::test]
async fn lnd_dependency_failed_install_does_not_publish_desired_installation() {
    let _test_lease = crate::app_ops::LND_TEST_LEASE.lock().await;
    let rt = Arc::new(MockRuntime::default());
    let orch = orch_with(rt.clone()).await;
    orch.insert_manifest_for_test(
        pull_manifest("failed-install-proof", "docker.io/library/alpine:3.22"),
        PathBuf::from("/synthetic"),
    )
    .await;
    *rt.fail_pull.lock().unwrap() = Some("synthetic pull failure".into());
    assert!(orch.install("failed-install-proof").await.is_err());
    assert!(!crate::crash_recovery::load_installed_apps(&orch.data_dir)
        .await
        .contains("failed-install-proof"));
    assert!(!rt
        .calls()
        .iter()
        .any(|c| c.starts_with("create_container:")));
}

#[tokio::test]
async fn lnd_dependency_inflight_parent_and_dependency_are_preserved() {
    let _test_lease = crate::app_ops::LND_TEST_LEASE.lock().await;
    for id in ["lnd", "lnd-tor"] {
        let (rt, orch) = lnd_dependency_fixture().await;
        rt.set_state("lnd", ContainerState::Running);
        let op = crate::app_ops::op_lock(id);
        let _guard = op.lock().await;
        let parent = orch.loaded("lnd").await.unwrap();
        let result = orch
            .ensure_running_with_mode(&parent, ReconcileMode::ExistingOnly)
            .await;
        assert!(result.is_err() || matches!(result, Ok(ReconcileAction::Left(_))));
        assert_lnd_dependency_read_only(&rt);
        assert!(!orch.data_dir.join("installed-apps.json").exists());
    }
}

#[tokio::test]
async fn lnd_dependency_reviewed_recipes_refuse_catalog_migration() {
    let _test_lease = crate::app_ops::LND_TEST_LEASE.lock().await;
    for id in ["lnd", "lnd-tor"] {
        let (rt, orch) = lnd_dependency_fixture().await;
        rt.set_state("lnd", ContainerState::Running);
        let path = orch
            .data_dir
            .join("update-transactions/installed-units")
            .join(format!("{id}.json"));
        tokio::fs::create_dir_all(path.parent().unwrap())
            .await
            .unwrap();
        let record = serde_json::to_vec(&serde_json::json!({
            "schema": 1, "operation": uuid::Uuid::new_v4().to_string(),
            "name": id, "body": "[Container]\nImage=retained-reviewed-image\n", "mode": 0o600,
        }))
        .unwrap();
        tokio::fs::write(&path, &record).await.unwrap();
        let parent = orch.loaded("lnd").await.unwrap();
        assert!(orch.ensure_lnd_tor(&parent).await.is_err());
        assert_eq!(tokio::fs::read(path).await.unwrap(), record);
        assert_lnd_dependency_read_only(&rt);
        assert!(!orch.data_dir.join("installed-apps.json").exists());
    }
}

#[tokio::test]
async fn lnd_dependency_waiting_parent_lock_rechecks_stop_decision() {
    let _test_lease = crate::app_ops::LND_TEST_LEASE.lock().await;
    let (rt, orch) = lnd_dependency_fixture().await;
    let orch = Arc::new(orch);
    rt.set_state("lnd", ContainerState::Running);
    let parent_lock = orch.app_lock("lnd").await;
    let guard = parent_lock.lock().await;
    let task = {
        let orch = orch.clone();
        tokio::spawn(async move {
            let parent = orch.loaded("lnd").await.unwrap();
            orch.ensure_running_with_mode(&parent, ReconcileMode::ExistingOnly)
                .await
        })
    };
    tokio::task::yield_now().await;
    assert!(!task.is_finished());
    crate::crash_recovery::mark_user_stopped(&orch.data_dir, "lnd").await;
    drop(guard);
    assert!(
        matches!(task.await.unwrap().unwrap(), ReconcileAction::Left(reason) if reason == "user-stopped")
    );
    assert_lnd_dependency_read_only(&rt);
}

#[tokio::test]
async fn lnd_dependency_global_lifecycle_lease_excludes_reconcile_during_uninstall() {
    let _test_lease = crate::app_ops::LND_TEST_LEASE.lock().await;
    let (rt, orch) = lnd_dependency_fixture().await;
    rt.set_state("lnd", ContainerState::Running);
    let guard = crate::container::update_transaction::Guard::acquire(&orch.data_dir).unwrap();
    let report = orch.reconcile_existing().await;
    assert_eq!(report.failures.len(), 1);
    assert_eq!(report.failures[0].0, "update-recovery");
    assert!(rt.calls().is_empty());
    crate::crash_recovery::mark_user_uninstalled(&orch.data_dir, "lnd").await;
    drop(guard);
    let report = fixture_reconcile_when_idle(&orch).await;
    assert!(report.failures.is_empty(), "{report:?}");
    assert_lnd_dependency_read_only(&rt);
    assert!(!orch.data_dir.join("installed-apps.json").exists());
}

#[tokio::test]
async fn lnd_dependency_staged_dependency_is_not_started_or_replaced() {
    let _test_lease = crate::app_ops::LND_TEST_LEASE.lock().await;
    let (rt, orch) = lnd_dependency_fixture().await;
    rt.set_state("lnd", ContainerState::Running);
    let image = format!("docker.io/library/alpine@sha256:{}", "a".repeat(64));
    let record = staged_update::StagedUpdate {
        manifest: pull_manifest("lnd-tor", &image),
        manifest_dir: PathBuf::from("/synthetic"),
        ready: true,
    };
    staged_update::save(&orch.data_dir, &record).await.unwrap();
    let parent = orch.loaded("lnd").await.unwrap();
    assert!(orch
        .ensure_running_with_mode(&parent, ReconcileMode::ExistingOnly)
        .await
        .unwrap_err()
        .to_string()
        .contains("lifecycle intent"));
    assert_eq!(
        staged_update::load(&orch.data_dir, "lnd-tor")
            .await
            .unwrap()
            .unwrap()
            .image()
            .unwrap(),
        image
    );
    assert_lnd_dependency_read_only(&rt);
}

#[tokio::test]
async fn lnd_dependency_restart_prepares_proxy_before_config_or_wallet_stop() {
    let _test_lease = crate::app_ops::LND_TEST_LEASE.lock().await;
    for failure in ["pull", "paused", "unverified-image"] {
        let units = tempfile::tempdir().unwrap();
        let image = format!("docker.io/library/alpine@sha256:{}", "c".repeat(64));
        lnd_dependency::TEST_QUALIFIED_IMAGE
            .scope(image.clone(), quadlet::TEST_UNIT_DIR.scope(units.path().to_owned(), async {
                let (rt, mut orch) = lnd_dependency_fixture().await;
                rt.set_state("lnd", ContainerState::Running);
                orch.insert_manifest_for_test(pull_manifest("lnd-tor", &image), PathBuf::from("/synthetic")).await;
                let data = tempfile::tempdir().unwrap();
                let conf_path = data.path().join("lnd.conf");
                let original = "alias=operator-name\nbitcoin.node=bitcoind\nbitcoind.rpchost=operator-bitcoin:8332\n";
                tokio::fs::write(&conf_path, original).await.unwrap();
                let wallet = data.path().join("wallet.db");
                tokio::fs::write(&wallet, b"untouched-wallet").await.unwrap();
                orch.set_lnd_paths(lnd::EnsurePaths { data_dir: data.path().to_owned(), conf_path: conf_path.clone() });
                let unit = units.path().join("lnd.container");
                let unit_body = "[Container]\nImage=original-lnd\n";
                tokio::fs::write(&unit, unit_body).await.unwrap();
                match failure {
                    "pull" => *rt.fail_pull.lock().unwrap() = Some("proxy pull unavailable".into()),
                    "paused" => rt.set_state("lnd-tor", ContainerState::Paused),
                    _ => rt.set_state("lnd-tor", ContainerState::Running),
                }
                let expected = match failure {
                    "pull" => "proxy pull unavailable",
                    "paused" => "stopped or paused",
                    _ => "Unknown accepted image",
                };
                // The package RPC uses stop + start, while internal callers
                // can use restart directly. Both must fail before wallet stop.
                for result in [orch.prepare_restart("lnd").await, orch.restart("lnd").await] {
                    let error = format!("{:#}", result.unwrap_err());
                    assert!(error.contains(expected), "{error}");
                }
                assert_eq!(tokio::fs::read_to_string(&conf_path).await.unwrap(), original);
                assert_eq!(tokio::fs::read(&wallet).await.unwrap(), b"untouched-wallet");
                assert_eq!(tokio::fs::read_to_string(&unit).await.unwrap(), unit_body);
                assert!(!rt.calls().iter().any(|c| c == "stop_container:lnd" || c == "start_container:lnd" || c == "remove_container:lnd"));
                assert!(matches!(rt.get_container_status("lnd").await.unwrap().state, ContainerState::Running));
            }))
            .await;
    }
}

#[tokio::test]
async fn lnd_dependency_synthetic_admission_pull_failure_and_repeat_preserve_parent() {
    let _test_lease = crate::app_ops::LND_TEST_LEASE.lock().await;
    // This is a fake runtime and task-local synthetic admission, NOT image
    // qualification. Exercise real install ordering and failure propagation.
    for fail in [true, false] {
        let units = tempfile::tempdir().unwrap();
        let image = format!("docker.io/library/alpine@sha256:{}", "b".repeat(64));
        lnd_dependency::TEST_QUALIFIED_IMAGE
            .scope(
                image.clone(),
                quadlet::TEST_UNIT_DIR.scope(units.path().to_owned(), async {
                    let (rt, orch) = lnd_dependency_fixture().await;
                    rt.set_state("lnd", ContainerState::Running);
                    orch.insert_manifest_for_test(
                        pull_manifest("lnd-tor", &image),
                        PathBuf::from("/synthetic"),
                    )
                    .await;
                    if fail {
                        *rt.fail_pull.lock().unwrap() = Some("synthetic pull failure".into());
                    }
                    let parent = orch.loaded("lnd").await.unwrap();
                    for _ in 0..2 {
                        assert!(matches!(orch.ensure_running_with_mode(&parent, ReconcileMode::ExistingOnly).await.unwrap(),
                            ReconcileAction::Left(reason) if reason == "dependency-missing-explicit-install"));
                    }
                    assert_lnd_dependency_read_only(&rt);
                    assert!(!orch.data_dir.join("installed-apps.json").exists());
                    // Explicit dependency acquisition still enforces qualified
                    // pull, immutable identity and no parent-wallet replacement.
                    let error = orch.ensure_lnd_tor(&parent).await.unwrap_err();
                    if fail {
                        assert!(format!("{error:#}").contains("synthetic pull failure"));
                        assert!(!orch.data_dir.join("installed-apps.json").exists());
                        assert!(!rt
                            .calls()
                            .iter()
                            .any(|c| c.starts_with("create_container:")));
                    } else {
                        // Installation succeeds but engine identity evidence is absent.
                        // A Running state alone must never let LND activate.
                        assert!(error.to_string().contains("Unknown accepted image"));
                        assert!(crate::crash_recovery::load_installed_apps(&orch.data_dir)
                            .await
                            .contains("lnd-tor"));
                        assert!(orch
                            .ensure_lnd_tor(&parent)
                            .await
                            .is_err());
                        assert_eq!(
                            rt.calls()
                                .iter()
                                .filter(|c| c.starts_with("pull_image:"))
                                .count(),
                            1
                        );
                        assert_eq!(
                            rt.calls()
                                .iter()
                                .filter(|c| c.starts_with("create_container:lnd-tor:"))
                                .count(),
                            1
                        );
                    }
                    assert!(!rt.calls().iter().any(|c| c == "stop_container:lnd"
                        || c == "start_container:lnd"
                        || c == "remove_container:lnd"));
                }),
            )
            .await;
    }
}

#[tokio::test]
async fn lnd_dependency_wait_allows_bootstrap_progress_but_is_bounded() {
    use std::time::Duration;
    let attempts = std::cell::Cell::new(0);
    lnd_dependency::wait_for_tor_bootstrap(
        Duration::from_secs(1),
        Duration::from_millis(1),
        || {
            attempts.set(attempts.get() + 1);
            std::future::ready(Ok(attempts.get() == 3))
        },
    )
    .await
    .unwrap();
    assert_eq!(attempts.get(), 3);
    let error = tokio::time::timeout(
        Duration::from_secs(1),
        lnd_dependency::wait_for_tor_bootstrap(
            Duration::from_millis(10),
            Duration::from_millis(1),
            || std::future::ready(Ok(false)),
        ),
    )
    .await
    .expect("bootstrap deadline must terminate the wait")
    .unwrap_err();
    assert!(error.to_string().contains("timed out"));
    // A stuck engine/log probe is bounded by the same total deadline.
    let error = tokio::time::timeout(
        Duration::from_secs(1),
        lnd_dependency::wait_for_tor_bootstrap(
            Duration::from_millis(10),
            Duration::from_millis(1),
            || std::future::pending::<Result<bool>>(),
        ),
    )
    .await
    .expect("bootstrap deadline must terminate the wait")
    .unwrap_err();
    assert!(error.to_string().contains("timed out"));
}

#[tokio::test]
async fn lnd_dependency_wait_does_not_retry_lifecycle_or_identity_errors() {
    use std::time::Duration;
    let attempts = std::cell::Cell::new(0);
    let error = lnd_dependency::wait_for_tor_bootstrap(
        Duration::from_secs(1),
        Duration::from_millis(1),
        || {
            attempts.set(attempts.get() + 1);
            std::future::ready(Err(anyhow::anyhow!("lifecycle or image changed")))
        },
    )
    .await
    .unwrap_err();
    assert_eq!(attempts.get(), 1);
    assert!(error.to_string().contains("lifecycle or image changed"));
}

#[tokio::test]
async fn lnd_dependency_startup_rechecks_decisions_state_and_exact_image() {
    let _test_lease = crate::app_ops::LND_TEST_LEASE.lock().await;
    for change in [
        "parent-stopped",
        "dependency-stopped",
        "paused",
        "replaced-image",
    ] {
        let (rt, orch) = lnd_dependency_fixture().await;
        let parent = orch.loaded("lnd").await.unwrap();
        let dependency = orch.loaded("lnd-tor").await.unwrap();
        let image = "synthetic-qualified-image";
        rt.set_state("lnd-tor", ContainerState::Running);
        rt.verified_images
            .lock()
            .unwrap()
            .insert(image.into(), "exact-image".into());
        rt.running_image_ids
            .lock()
            .unwrap()
            .insert("lnd-tor".into(), "exact-image".into());
        orch.lnd_tor_startup_guard(&parent, &dependency, "lnd-tor", image)
            .await
            .unwrap();
        match change {
            "parent-stopped" => {
                crate::crash_recovery::mark_user_stopped(&orch.data_dir, "lnd").await
            }
            "dependency-stopped" => {
                crate::crash_recovery::mark_user_stopped(&orch.data_dir, "lnd-tor").await
            }
            "paused" => rt.set_state("lnd-tor", ContainerState::Paused),
            _ => {
                rt.running_image_ids
                    .lock()
                    .unwrap()
                    .insert("lnd-tor".into(), "different-image".into());
            }
        }
        assert!(
            orch.lnd_tor_startup_guard(&parent, &dependency, "lnd-tor", image)
                .await
                .is_err(),
            "{change}"
        );
        assert!(
            rt.calls()
                .iter()
                .all(|c| c.starts_with("get_container_status:") || c.starts_with("verify_image:")),
            "{:?}",
            rt.calls()
        );
    }
}

#[test]
fn lnd_dependency_probe_scopes_only_ordinary_running_container_exec() {
    let image = "registry.example/qualified@sha256:exact";
    let parent = "lnd;not-shell-code";
    for protected in [false, true] {
        for running in [false, true] {
            let command = lnd_dependency::tor_request_probe(running, parent, image, protected);
            let std = command.as_std();
            let args: Vec<_> = std.get_args().map(|s| s.to_str().unwrap()).collect();
            let scoped = running && !protected;
            assert_eq!(
                std.get_program(),
                if scoped { "systemd-run" } else { "podman" }
            );
            let prefix = if scoped {
                assert_eq!(
                    &args[..5],
                    &["--user", "--scope", "--quiet", "--collect", "podman"]
                );
                5
            } else {
                0
            };
            if running {
                assert_eq!(
                    &args[prefix..prefix + 4],
                    &["exec", parent, "/bin/sh", "-c"]
                );
            } else {
                assert_eq!(
                    &args[..7],
                    &[
                        "run",
                        "--rm",
                        "--pull=never",
                        "--network=archy-net",
                        "--entrypoint=/bin/sh",
                        image,
                        "-c"
                    ]
                );
            }
            assert_eq!(
                args.last().unwrap(),
                &"printf '\\005\\001\\000' | nc -w 2 lnd-tor 9050"
            );
            assert!(!args
                .iter()
                .any(|arg| *arg == "sudo" || arg.contains("--privileged")));
        }
    }
}
