//! Safe bootstrap and explicit account-preserving password migration.
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{Read, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::Path,
};

pub(crate) fn supported(app: &str) -> bool {
    matches!(app, "photoprism" | "grafana")
}

pub(crate) fn read_private(path: &Path) -> Result<String> {
    let mut file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    anyhow::ensure!(
        meta.is_file() && meta.permissions().mode() & 0o077 == 0,
        "Requires private app credential storage"
    );
    let mut value = String::new();
    std::io::Read::by_ref(&mut file)
        .take(8193)
        .read_to_string(&mut value)?;
    anyhow::ensure!(
        !value.trim().is_empty() && value.len() <= 8192,
        "Invalid app credential storage"
    );
    Ok(value)
}

pub(crate) fn write_private(path: &Path, value: &str) -> Result<()> {
    let parent = path.parent().context("Invalid credential path")?;
    fs::create_dir_all(parent)?;
    let temp = parent.join(format!(".app-admin-{}.tmp", uuid::Uuid::new_v4()));
    let result = (|| -> Result<()> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&temp)?;
        file.write_all(value.as_bytes())?;
        file.sync_all()?;
        fs::rename(&temp, path)?;
        fs::File::open(parent)?.sync_all()?;
        Ok(())
    })();
    if temp.exists() {
        let _ = fs::remove_file(&temp);
    }
    result
}

fn random_password() -> Result<String> {
    let mut bytes = [0u8; 32];
    crate::entropy::draw_key_bytes(&mut rand::rngs::OsRng, &mut bytes)
        .map_err(|e| anyhow::anyhow!("App credential entropy unavailable: {e}"))?;
    Ok(hex::encode(bytes))
}

/// Never overwrite an account's password by guessing whether an existing
/// database still uses a shipped default. Existing data requires the explicit
/// native-API migration below. Missing/unreadable keys do not self-heal.
pub(crate) fn initial_password(secrets: &Path, data: &Path, app: &str) -> Result<String> {
    anyhow::ensure!(supported(app), "Invalid managed administrator app");
    anyhow::ensure!(
        !secrets.join(format!("{app}-admin-rotation.json")).exists(),
        "Requires completion of pending app administrator password rotation"
    );
    let path = secrets.join(format!("{app}-admin-password"));
    if fs::symlink_metadata(&path).is_ok() {
        let password = read_private(&path)?.trim().to_string();
        anyhow::ensure!(
            password.len() >= 16 && !password.contains("${"),
            "Requires app administrator password rotation"
        );
        return Ok(password);
    }
    let existing = match fs::read_dir(data) {
        Ok(mut entries) => entries.next().transpose()?.is_some(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(e.into()),
    };
    anyhow::ensure!(
        !existing,
        "Requires app administrator password migration; existing accounts and data preserved"
    );
    let password = random_password()?;
    fs::create_dir_all(secrets)?;
    // First writer wins: no concurrent bootstrap can replace another's key.
    let mut file = match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&path)
    {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return read_private(&path),
        Err(e) => return Err(e.into()),
    };
    file.write_all(password.as_bytes())?;
    file.sync_all()?;
    fs::File::open(secrets)?.sync_all()?;
    Ok(password)
}

#[derive(Clone)]
pub(crate) struct Account {
    pub id: String,
    pub token: Option<String>,
}

pub(crate) trait NativeAdmin: Sync {
    fn authenticate(
        &self,
        user: &str,
        password: &str,
    ) -> impl std::future::Future<Output = Result<Option<Account>>> + Send;
    fn change(
        &self,
        user: &str,
        old: &str,
        new: &str,
        account: &Account,
    ) -> impl std::future::Future<Output = Result<()>> + Send;
    fn close(&self, account: &Account) -> impl std::future::Future<Output = ()> + Send;
}

#[derive(Serialize, Deserialize)]
struct Pending {
    username: String,
    password: String,
    account_id: String,
}

/// Caller holds the app lifecycle lock and has consumed fresh node auth.
/// Persist the candidate before contacting the app. If the response is lost,
/// retry verifies the same candidate before issuing another password change.
/// The canonical credential is promoted only after a new native login proves
/// the password and unchanged account ID. No account/data/lifecycle rollback.
pub(crate) async fn rotate(
    secrets: &Path,
    app: &str,
    username: &str,
    old: &str,
    native: &impl NativeAdmin,
) -> Result<()> {
    anyhow::ensure!(supported(app), "Invalid managed administrator app");
    anyhow::ensure!(
        !username.is_empty() && username.len() <= 128,
        "Invalid app username"
    );
    let pending_path = secrets.join(format!("{app}-admin-rotation.json"));
    let pending = if pending_path.try_exists()? {
        let pending: Pending = serde_json::from_str(&read_private(&pending_path)?)?;
        anyhow::ensure!(
            pending.username == username,
            "Invalid pending rotation username"
        );
        pending
    } else {
        let account = native
            .authenticate(username, old)
            .await?
            .context("Incorrect app administrator password")?;
        let pending = Pending {
            username: username.into(),
            password: random_password()?,
            account_id: account.id.clone(),
        };
        native.close(&account).await;
        write_private(&pending_path, &serde_json::to_string(&pending)?)?;
        pending
    };
    if let Some(account) = native.authenticate(username, &pending.password).await? {
        let same = account.id == pending.account_id;
        native.close(&account).await;
        anyhow::ensure!(same, "Invalid app account identity after rotation");
    } else {
        let account = native
            .authenticate(username, old)
            .await?
            .context("Incorrect app password; pending recovery credential preserved")?;
        if account.id != pending.account_id {
            native.close(&account).await;
            anyhow::bail!("Invalid app account identity before rotation");
        }
        let result = native
            .change(username, old, &pending.password, &account)
            .await;
        native.close(&account).await;
        result.context(
            "Requires retry of app password rotation; pending recovery credential preserved",
        )?;
        let verified = native
            .authenticate(username, &pending.password)
            .await?
            .context(
            "Requires retry of app password verification; pending recovery credential preserved",
        )?;
        let same = verified.id == pending.account_id;
        native.close(&verified).await;
        anyhow::ensure!(same, "Invalid app account identity after rotation");
    }
    write_private(&secrets.join(format!("{app}-admin-username")), username)?;
    write_private(
        &secrets.join(format!("{app}-admin-password")),
        &pending.password,
    )?;
    fs::remove_file(&pending_path)?;
    fs::File::open(secrets)?.sync_all()?;
    Ok(())
}

/// Direct loopback transport only. Never follow a redirect or use an ambient
/// proxy when carrying app credentials. No request/response secret is logged.
pub(crate) struct HttpAdmin {
    pub app: String,
    pub base: String,
    pub client: reqwest::Client,
}
impl HttpAdmin {
    pub(crate) fn new(app: &str, port: u16) -> Result<Self> {
        anyhow::ensure!(supported(app), "Invalid managed administrator app");
        Ok(Self {
            app: app.into(),
            base: format!("http://127.0.0.1:{port}"),
            client: reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(std::time::Duration::from_secs(8))
                .build()?,
        })
    }
}

async fn bounded_json(mut response: reqwest::Response) -> Result<serde_json::Value> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        anyhow::ensure!(
            bytes.len() + chunk.len() <= 256 * 1024,
            "Invalid app authentication response size"
        );
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).context("Invalid app authentication response")
}

impl NativeAdmin for HttpAdmin {
    async fn authenticate(&self, user: &str, password: &str) -> Result<Option<Account>> {
        let request = if self.app == "grafana" {
            self.client
                .get(format!("{}/api/user", self.base))
                .basic_auth(user, Some(password))
        } else {
            self.client
                .post(format!("{}/api/v1/session", self.base))
                .json(&serde_json::json!({"username":user,"password":password}))
        };
        let response = request
            .send()
            .await
            .context("App authentication unavailable")?;
        if response.status() == reqwest::StatusCode::UNAUTHORIZED {
            return Ok(None);
        }
        anyhow::ensure!(response.status().is_success(), "App authentication refused");
        let json = bounded_json(response).await?;
        if self.app == "grafana" {
            anyhow::ensure!(
                json["login"] == user && json["isGrafanaAdmin"] == true,
                "Forbidden: app administrator account required"
            );
            let id = json["id"]
                .as_u64()
                .context("Invalid Grafana account identity")?;
            Ok(Some(Account {
                id: id.to_string(),
                token: None,
            }))
        } else {
            anyhow::ensure!(
                json["user"]["Name"] == user
                    && matches!(json["user"]["Role"].as_str(), Some("admin" | "superadmin")),
                "Forbidden: app administrator account required"
            );
            let id = json["user"]["UID"]
                .as_str()
                .context("Invalid PhotoPrism account identity")?;
            anyhow::ensure!(
                !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric()),
                "Invalid PhotoPrism account identity"
            );
            let token = json
                .get("access_token")
                .or_else(|| json.get("id"))
                .and_then(|v| v.as_str())
                .context("Invalid PhotoPrism session")?;
            anyhow::ensure!(!token.is_empty(), "Invalid PhotoPrism session");
            Ok(Some(Account {
                id: id.into(),
                token: Some(token.into()),
            }))
        }
    }

    async fn change(&self, user: &str, old: &str, new: &str, account: &Account) -> Result<()> {
        let request = if self.app == "grafana" {
            self.client
                .put(format!("{}/api/user/password", self.base))
                .basic_auth(user, Some(old))
                .json(&serde_json::json!({"oldPassword":old,"newPassword":new,"confirmNew":new}))
        } else {
            self.client
                .put(format!(
                    "{}/api/v1/users/{}/password",
                    self.base, account.id
                ))
                .header(
                    "X-Session-ID",
                    account.token.as_deref().context("Invalid app session")?,
                )
                .json(&serde_json::json!({"old":old,"new":new}))
        };
        let response = request
            .send()
            .await
            .context("App password change unavailable")?;
        anyhow::ensure!(
            response.status().is_success(),
            "App password change refused"
        );
        Ok(())
    }

    async fn close(&self, account: &Account) {
        if let Some(token) = &account.token {
            let _ = self
                .client
                .delete(format!("{}/api/v1/session", self.base))
                .header("X-Session-ID", token)
                .send()
                .await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Mutex,
    };
    struct Fixture {
        password: Mutex<String>,
        changes: AtomicUsize,
        lose_reply: AtomicBool,
        refuse: bool,
    }
    impl NativeAdmin for Fixture {
        async fn authenticate(&self, _user: &str, password: &str) -> Result<Option<Account>> {
            Ok(
                (password == *self.password.lock().unwrap()).then(|| Account {
                    id: "existing-admin".into(),
                    token: None,
                }),
            )
        }
        async fn change(
            &self,
            _user: &str,
            old: &str,
            new: &str,
            _account: &Account,
        ) -> Result<()> {
            anyhow::ensure!(!self.refuse, "fixture refusal");
            assert_eq!(old, *self.password.lock().unwrap());
            *self.password.lock().unwrap() = new.into();
            self.changes.fetch_add(1, Ordering::SeqCst);
            anyhow::ensure!(
                !self.lose_reply.swap(false, Ordering::SeqCst),
                "fixture lost response"
            );
            Ok(())
        }
        async fn close(&self, _account: &Account) {}
    }
    fn fixture(refuse: bool, lose_reply: bool) -> Fixture {
        Fixture {
            password: Mutex::new("old-user-password".into()),
            changes: AtomicUsize::new(0),
            lose_reply: AtomicBool::new(lose_reply),
            refuse,
        }
    }
    #[test]
    fn bootstrap_is_unique_stable_and_never_overwrites_existing_accounts() {
        let dir = tempfile::tempdir().unwrap();
        let secrets = dir.path().join("secrets");
        let data = dir.path().join("photoprism");
        let first = initial_password(&secrets, &data, "photoprism").unwrap();
        assert_eq!(
            first,
            initial_password(&secrets, &data, "photoprism").unwrap()
        );
        assert_ne!(
            first,
            initial_password(&secrets, &dir.path().join("grafana"), "grafana").unwrap()
        );
        fs::create_dir_all(&data).unwrap();
        fs::write(data.join("database"), b"user data").unwrap();
        fs::remove_file(secrets.join("photoprism-admin-password")).unwrap();
        assert!(initial_password(&secrets, &data, "photoprism").is_err());
        assert_eq!(fs::read(data.join("database")).unwrap(), b"user data");
    }
    #[tokio::test]
    async fn native_rotation_verifies_and_recovers_lost_reply_without_resetting_again() {
        let dir = tempfile::tempdir().unwrap();
        let app = fixture(false, true);
        write_private(
            &dir.path().join("photoprism-admin-password"),
            "previous-file",
        )
        .unwrap();
        assert!(
            rotate(dir.path(), "photoprism", "admin", "old-user-password", &app)
                .await
                .is_err()
        );
        assert_eq!(
            read_private(&dir.path().join("photoprism-admin-password")).unwrap(),
            "previous-file"
        );
        assert!(dir.path().join("photoprism-admin-rotation.json").exists());
        rotate(dir.path(), "photoprism", "admin", "old-user-password", &app)
            .await
            .unwrap();
        assert_eq!(app.changes.load(Ordering::SeqCst), 1);
        assert_eq!(
            read_private(&dir.path().join("photoprism-admin-password")).unwrap(),
            *app.password.lock().unwrap()
        );
        assert!(!dir.path().join("photoprism-admin-rotation.json").exists());
    }
    #[tokio::test]
    async fn native_refusal_retains_original_and_pending_recovery() {
        let dir = tempfile::tempdir().unwrap();
        let app = fixture(true, false);
        write_private(
            &dir.path().join("grafana-admin-password"),
            "existing-secret",
        )
        .unwrap();
        assert!(
            rotate(dir.path(), "grafana", "admin", "old-user-password", &app)
                .await
                .is_err()
        );
        assert_eq!(*app.password.lock().unwrap(), "old-user-password");
        assert_eq!(
            read_private(&dir.path().join("grafana-admin-password")).unwrap(),
            "existing-secret"
        );
        assert!(dir.path().join("grafana-admin-rotation.json").exists());
    }

    /// Exercise the actual HTTP adapter against native-protocol fixture
    /// servers. The fixture retains a second user and unrelated app data.
    #[tokio::test]
    async fn native_http_protocol_preserves_account_identity_and_other_data() {
        use base64::Engine;
        use hyper::{
            service::{make_service_fn, service_fn},
            Body, Request, Response, Server,
        };
        use std::{convert::Infallible, sync::Arc};
        for app in ["grafana", "photoprism"] {
            let fixture = Arc::new(fixture(false, false));
            let fixture_server = fixture.clone();
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let port = listener.local_addr().unwrap().port();
            let server = Server::from_tcp(listener).unwrap().serve(make_service_fn(move |_| {
                let fixture = fixture_server.clone();
                async move { Ok::<_, Infallible>(service_fn(move |request: Request<Body>| {
                    let fixture = fixture.clone();
                    async move {
                        let path = request.uri().path().to_string();
                        let method = request.method().clone();
                        let basic = request.headers().get("Authorization").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
                        let token = request.headers().get("X-Session-ID").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
                        let bytes = hyper::body::to_bytes(request.into_body()).await.unwrap();
                        let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
                        let expected = format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("admin:{}", fixture.password.lock().unwrap())));
                        let mut status = 200;
                        let result = match (method.as_str(), path.as_str()) {
                            ("GET", "/api/user") if basic == expected => serde_json::json!({"id":1,"login":"admin","isGrafanaAdmin":true}),
                            ("POST", "/api/v1/session") if json["username"] == "admin" && json["password"] == *fixture.password.lock().unwrap() =>
                                serde_json::json!({"id":"fixture-session", "user":{"UID":"u123","Name":"admin","Role":"admin"}}),
                            ("PUT", "/api/user/password") if basic == expected => {
                                assert_eq!(json["oldPassword"], *fixture.password.lock().unwrap());
                                assert_eq!(json["newPassword"], json["confirmNew"]);
                                *fixture.password.lock().unwrap() = json["newPassword"].as_str().unwrap().into();
                                fixture.changes.fetch_add(1, Ordering::SeqCst);
                                serde_json::json!({"message":"changed"})
                            },
                            ("PUT", "/api/v1/users/u123/password") if token == "fixture-session" => {
                                assert_eq!(json["old"], *fixture.password.lock().unwrap());
                                *fixture.password.lock().unwrap() = json["new"].as_str().unwrap().into();
                                fixture.changes.fetch_add(1, Ordering::SeqCst);
                                serde_json::json!({"message":"changed"})
                            },
                            ("DELETE", "/api/v1/session") if token == "fixture-session" => serde_json::json!({}),
                            _ => { status = 401; serde_json::json!({"error":"invalid credentials"}) },
                        };
                        Ok::<_, Infallible>(Response::builder().status(status).body(Body::from(result.to_string())).unwrap())
                    }
                })) }
            }));
            let task = tokio::spawn(server);
            let directory = tempfile::tempdir().unwrap();
            let retained = directory.path().join("existing-app-data");
            fs::write(&retained, b"photos dashboards and other user accounts").unwrap();
            let native = HttpAdmin::new(app, port).unwrap();
            rotate(directory.path(), app, "admin", "old-user-password", &native)
                .await
                .unwrap();
            assert_eq!(fixture.changes.load(Ordering::SeqCst), 1);
            assert_eq!(
                read_private(&directory.path().join(format!("{app}-admin-password"))).unwrap(),
                *fixture.password.lock().unwrap()
            );
            assert_eq!(
                fs::read(&retained).unwrap(),
                b"photos dashboards and other user accounts"
            );
            task.abort();
        }
    }
}
