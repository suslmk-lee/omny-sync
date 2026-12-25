use std::{
    collections::{HashMap, HashSet},
    path::Path,
    time::{Duration, SystemTime},
};

use anyhow::{anyhow, bail, Context, Result};
use async_trait::async_trait;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use reqwest::{Response, Url};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::Mutex,
};

use super::{AccountInfo, Folder, StorageConnector};
use crate::models::{ExportFormat, FileFilter, FileMetadata};

const AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const API: &str = "https://www.googleapis.com/drive/v3";
const SCOPE: &str = "https://www.googleapis.com/auth/drive.readonly";
const FOLDER_MIME: &str = "application/vnd.google-apps.folder";
/// Error text for a sign-in that has to be redone; the app looks for it to notify the user.
pub const EXPIRED: &str = "Google 로그인이 만료되었습니다. 소스에서 계정을 다시 연결해 주세요.";

/// Everything secret about one account lives in one OS-keychain entry as JSON.
#[derive(Default, Serialize, Deserialize)]
pub struct Credentials {
    pub client_id: String,
    pub client_secret: String,
    pub refresh_token: Option<String>,
    pub email: Option<String>,
}

impl Credentials {
    fn entry(account: i64) -> Result<keyring::Entry> {
        // Account 1 keeps the entry name used before accounts existed, so upgrading
        // doesn't sign anyone out.
        let user = if account == 1 { "gdrive".to_owned() } else { format!("account:{account}") };
        Ok(keyring::Entry::new("omni-sync", &user)?)
    }
    pub fn load(account: i64) -> Option<Self> {
        serde_json::from_str(&Self::entry(account).ok()?.get_password().ok()?).ok()
    }
    pub fn save(&self, account: i64) -> Result<()> {
        Ok(Self::entry(account)?.set_password(&serde_json::to_string(self)?)?)
    }
    pub fn clear(account: i64) -> Result<()> {
        match Self::entry(account)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    expires_in: u64,
    refresh_token: Option<String>,
}

#[derive(Deserialize)]
struct FileList {
    #[serde(rename = "nextPageToken")]
    next_page_token: Option<String>,
    #[serde(default)]
    files: Vec<DriveFile>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DriveFile {
    id: String,
    name: String,
    mime_type: String,
    size: Option<String>, // Drive sends int64 as a string
    md5_checksum: Option<String>,
    modified_time: Option<String>,
    created_time: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChangeList {
    next_page_token: Option<String>,
    new_start_page_token: Option<String>,
    #[serde(default)]
    changes: Vec<Change>,
}

#[derive(Deserialize)]
struct Change {
    #[serde(default)]
    removed: bool,
    file: Option<ChangedFile>,
}

#[derive(Deserialize)]
struct ChangedFile {
    #[serde(default)]
    parents: Vec<String>,
    #[serde(default)]
    trashed: bool,
}

/// A change matters if it left a live file or folder directly inside a folder we sync.
/// Deletions don't: nothing is ever removed locally.
fn is_relevant(change: &Change, folders: &HashSet<String>) -> bool {
    match &change.file {
        Some(f) if !change.removed && !f.trashed => f.parents.iter().any(|p| folders.contains(p)),
        _ => false,
    }
}

/// Where the account's change feed stood when a folder tree was last listed.
struct Watch {
    root: String,
    folders: HashSet<String>,
    page_token: String,
}

pub struct GDrive {
    account: i64,
    http: reqwest::Client,
    /// One change-feed position per synced folder. Kept in memory only: after a restart the
    /// first scheduled run of each rule is a full listing.
    watch: Mutex<Vec<Watch>>,
    /// Cached access token and when it stops being usable. Wall-clock time: `Instant` stands
    /// still while the Mac sleeps, which made an hours-old token look fresh after waking.
    token: Mutex<Option<(String, SystemTime)>>,
}

/// Turn a non-2xx response into an error that carries Google's explanation.
async fn check(resp: Response) -> Result<Response> {
    if resp.status().is_success() {
        return Ok(resp);
    }
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    bail!("Google API {status}: {}", explain(&body))
}

/// Google's own one-line explanation out of an error body, or the start of the body.
fn explain(body: &str) -> String {
    let json: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
    let message = json.pointer("/error/message").or_else(|| json.get("error_description")).and_then(|m| m.as_str());
    // The token endpoint's `error` code (`invalid_grant`, ...) is matched on by callers: keep it.
    match (json.get("error").and_then(|e| e.as_str()), message) {
        (Some(code), Some(m)) => format!("{code}: {m}"),
        (Some(code), None) => code.to_string(),
        (None, Some(m)) => m.to_string(),
        (None, None) => body.chars().take(300).collect(),
    }
}

/// Accept a bare folder ID or a pasted `https://drive.google.com/drive/folders/<id>?...` URL.
fn parse_folder_id(input: &str) -> &str {
    let s = input.trim();
    let s = s.split(['?', '#']).next().unwrap_or(s);
    s.trim_end_matches('/').rsplit('/').next().unwrap_or(s)
}

/// (export MIME type, file extension) for a Google-native document, or None to skip it.
fn export_target(mime: &str, format: ExportFormat) -> Option<(&'static str, &'static str)> {
    let office = match mime {
        "application/vnd.google-apps.document" => ("application/vnd.openxmlformats-officedocument.wordprocessingml.document", "docx"),
        "application/vnd.google-apps.spreadsheet" => ("application/vnd.openxmlformats-officedocument.spreadsheetml.sheet", "xlsx"),
        "application/vnd.google-apps.presentation" => ("application/vnd.openxmlformats-officedocument.presentationml.presentation", "pptx"),
        _ => return None, // forms, shortcuts, maps, ... have no file form
    };
    match format {
        ExportFormat::Office => Some(office),
        ExportFormat::Pdf => Some(("application/pdf", "pdf")),
        ExportFormat::Skip => None,
    }
}

impl GDrive {
    pub fn new(account: i64) -> Self {
        Self { account, http: super::http_client(), watch: Default::default(), token: Default::default() }
    }

    async fn request_token(&self, form: &[(&str, &str)]) -> Result<TokenResponse> {
        let resp = check(self.http.post(TOKEN_URL).form(form).send().await?).await?;
        let tok: TokenResponse = resp.json().await?;
        let expiry = SystemTime::now() + Duration::from_secs(tok.expires_in.saturating_sub(60));
        *self.token.lock().await = Some((tok.access_token.clone(), expiry));
        Ok(tok)
    }

    async fn access_token(&self) -> Result<String> {
        if let Some((tok, expiry)) = &*self.token.lock().await {
            if SystemTime::now() < *expiry {
                return Ok(tok.clone());
            }
        }
        let creds = Credentials::load(self.account).context("Google 계정이 연결되지 않았습니다")?;
        let refresh = creds.refresh_token.clone().context("Google 계정이 연결되지 않았습니다")?;
        let refreshed = self
            .request_token(&[
                ("grant_type", "refresh_token"),
                ("refresh_token", &refresh),
                ("client_id", &creds.client_id),
                ("client_secret", &creds.client_secret),
            ])
            .await;
        let tok = match refreshed {
            Ok(tok) => tok,
            // Google answers `invalid_grant` when the sign-in has expired or was revoked (after
            // 7 days for OAuth clients in testing). Retrying can't fix that: drop the dead token,
            // so the account shows up as disconnected and the user is asked to sign in again.
            Err(e) if format!("{e:#}").contains("invalid_grant") => {
                let _ = Credentials { refresh_token: None, ..creds }.save(self.account);
                bail!("{EXPIRED}");
            }
            Err(e) => return Err(e.context("Google 토큰을 갱신하지 못했습니다")),
        };
        Ok(tok.access_token)
    }
}

/// Wait on the loopback listener for Google's redirect and return the `code`,
/// ignoring stray requests (favicon, port scans) that don't carry our `state`.
async fn wait_for_code(listener: &TcpListener, state: &str) -> Result<String> {
    loop {
        let (mut sock, _) = listener.accept().await?;
        let mut buf = vec![0u8; 8192];
        let n = sock.read(&mut buf).await.unwrap_or(0);
        let head = String::from_utf8_lossy(&buf[..n]);
        let path = head.split_whitespace().nth(1).unwrap_or("/");
        let Ok(url) = Url::parse(&format!("http://127.0.0.1{path}")) else { continue };
        let param = |k: &str| url.query_pairs().find(|(key, _)| key == k).map(|(_, v)| v.into_owned());

        if param("state").as_deref() != Some(state) {
            let _ = sock.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
            continue;
        }
        let result = match (param("code"), param("error")) {
            (Some(code), _) => Ok(code),
            (None, err) => Err(anyhow!("Google 인증 거부됨: {}", err.unwrap_or_default())),
        };
        let body = if result.is_ok() { "OmniSync 인증 완료. 이 창을 닫아도 됩니다." } else { "OmniSync 인증 실패. 앱으로 돌아가 다시 시도해 주세요." };
        let _ = sock
            .write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes())
            .await;
        return result;
    }
}

#[async_trait]
impl StorageConnector for GDrive {
    fn info(&self) -> AccountInfo {
        match Credentials::load(self.account) {
            Some(c) => AccountInfo { connected: c.refresh_token.is_some(), identity: c.email, configured: true },
            None => AccountInfo::default(),
        }
    }

    fn configure(&self, fields: &HashMap<String, String>) -> Result<()> {
        let get = |key| fields.get(key).map(|v| v.trim()).filter(|v| !v.is_empty());
        match (get("client_id"), get("client_secret")) {
            (Some(id), Some(secret)) => Credentials { client_id: id.into(), client_secret: secret.into(), ..Default::default() }.save(self.account),
            (None, None) if Credentials::load(self.account).is_some() => Ok(()),
            // A second Google account can sign in through the OAuth client of the first.
            (None, None) => match Credentials::load(1).filter(|_| self.account != 1) {
                Some(first) => Credentials { client_id: first.client_id, client_secret: first.client_secret, ..Default::default() }.save(self.account),
                None => bail!("OAuth 클라이언트 ID와 Secret을 입력해 주세요"),
            },
            _ => bail!("OAuth 클라이언트 ID와 Secret을 둘 다 입력해 주세요"),
        }
    }

    /// OAuth2 authorization-code flow for installed apps: loopback redirect + PKCE + state.
    async fn authenticate(&self) -> Result<()> {
        let mut creds = Credentials::load(self.account).context("OAuth 클라이언트 ID/Secret을 먼저 입력해 주세요")?;

        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let redirect = format!("http://127.0.0.1:{}", listener.local_addr()?.port());
        let state = URL_SAFE_NO_PAD.encode(rand::random::<[u8; 16]>());
        let verifier = URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>());
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));

        let url = Url::parse_with_params(
            AUTH_URL,
            &[
                ("client_id", creds.client_id.as_str()),
                ("redirect_uri", &redirect),
                ("response_type", "code"),
                ("scope", SCOPE),
                ("access_type", "offline"),
                ("prompt", "consent"), // guarantees a refresh_token on re-connect
                ("state", &state),
                ("code_challenge", &challenge),
                ("code_challenge_method", "S256"),
            ],
        )?;
        tauri_plugin_opener::open_url(url.as_str(), None::<&str>).context("브라우저를 열 수 없습니다")?;

        let code = tokio::time::timeout(Duration::from_secs(300), wait_for_code(&listener, &state))
            .await
            .context("인증 시간 초과 (5분)")??;

        let tok = self
            .request_token(&[
                ("grant_type", "authorization_code"),
                ("code", &code),
                ("code_verifier", &verifier),
                ("redirect_uri", &redirect),
                ("client_id", &creds.client_id),
                ("client_secret", &creds.client_secret),
            ])
            .await?;
        creds.refresh_token = Some(tok.refresh_token.context("Google이 refresh token을 주지 않았습니다")?);

        #[derive(Deserialize)]
        struct About { user: User }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct User { email_address: Option<String> }
        let about = self.http.get(format!("{API}/about?fields=user(emailAddress)")).bearer_auth(&tok.access_token).send().await?;
        creds.email = check(about).await?.json::<About>().await.ok().and_then(|a| a.user.email_address);

        creds.save(self.account)
    }

    async fn sign_out(&self) -> Result<()> {
        *self.token.lock().await = None;
        self.watch.lock().await.clear();
        Credentials::clear(self.account)
    }

    async fn list_files(&self, folder_id: &str, filter: &FileFilter) -> Result<Vec<FileMetadata>> {
        // Take the change-feed position before listing, so nothing that lands mid-listing is missed.
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Start { start_page_token: String }
        let start = self.http.get(format!("{API}/changes/startPageToken")).bearer_auth(self.access_token().await?).query(&[("supportsAllDrives", "true")]);
        let page_token = check(start.send().await?).await?.json::<Start>().await?.start_page_token;

        let root = parse_folder_id(folder_id).to_string();
        let mut folders = HashSet::new();
        let mut out = Vec::new();
        let mut stack = vec![(root.clone(), String::new())];
        while let Some((folder, dir)) = stack.pop() {
            folders.insert(folder.clone());
            // The folder id is user input going into a query string literal: escape it.
            let q = format!("'{}' in parents and trashed = false", folder.replace('\\', "\\\\").replace('\'', "\\'"));
            let mut page: Option<String> = None;
            loop {
                let mut req = self.http.get(format!("{API}/files")).bearer_auth(self.access_token().await?).query(&[
                    ("q", q.as_str()),
                    ("fields", "nextPageToken,files(id,name,mimeType,size,md5Checksum,modifiedTime,createdTime)"),
                    ("pageSize", "1000"),
                    ("supportsAllDrives", "true"),
                    ("includeItemsFromAllDrives", "true"),
                ]);
                if let Some(p) = &page {
                    req = req.query(&[("pageToken", p)]);
                }
                let list: FileList = check(req.send().await?).await?.json().await?;

                for f in list.files {
                    let join = |name: &str| if dir.is_empty() { name.to_string() } else { format!("{dir}/{name}") };
                    if f.mime_type == FOLDER_MIME {
                        // Names are sanitized by the engine; here '/' must stay a pure separator.
                        stack.push((f.id, join(&f.name.replace('/', "_"))));
                        continue;
                    }
                    let (name, export_mime) = if f.mime_type.starts_with("application/vnd.google-apps") {
                        match export_target(&f.mime_type, filter.export) {
                            Some((mime, ext)) => (format!("{}.{ext}", f.name), Some(mime.to_string())),
                            None => continue,
                        }
                    } else {
                        (f.name, None)
                    };
                    let size = f.size.and_then(|s| s.parse().ok());
                    // An old file uploaded today keeps its old modifiedTime, so "recent" means
                    // whichever is later: added to Drive, or modified.
                    let changed = f.created_time.as_deref().max(f.modified_time.as_deref()).unwrap_or_default();
                    if !filter.matches(&join(&name.replace('/', "_")), size, changed) {
                        continue;
                    }
                    out.push(FileMetadata {
                        id: f.id,
                        name,
                        rel_dir: dir.clone(),
                        mime_type: f.mime_type,
                        size,
                        md5: f.md5_checksum,
                        modified_time: f.modified_time.unwrap_or_default(),
                        export_mime,
                    });
                }
                page = list.next_page_token;
                if page.is_none() {
                    break;
                }
            }
        }
        let mut watches = self.watch.lock().await;
        watches.retain(|w| w.root != root);
        watches.push(Watch { root, folders, page_token });
        Ok(out)
    }

    async fn list_folders(&self, parent: Option<&str>) -> Result<Vec<Folder>> {
        let parent = parent.map(parse_folder_id).filter(|p| !p.is_empty()).unwrap_or("root");
        let q = format!("'{}' in parents and mimeType = '{FOLDER_MIME}' and trashed = false", parent.replace('\\', "\\\\").replace('\'', "\\'"));
        let mut out = Vec::new();
        let mut page: Option<String> = None;
        loop {
            let mut req = self.http.get(format!("{API}/files")).bearer_auth(self.access_token().await?).query(&[
                ("q", q.as_str()),
                ("fields", "nextPageToken,files(id,name,mimeType)"),
                ("orderBy", "name"),
                ("pageSize", "1000"),
                ("supportsAllDrives", "true"),
                ("includeItemsFromAllDrives", "true"),
            ]);
            if let Some(p) = &page {
                req = req.query(&[("pageToken", p)]);
            }
            let list: FileList = check(req.send().await?).await?.json().await?;
            out.extend(list.files.into_iter().map(|f| Folder { id: f.id, name: f.name }));
            page = list.next_page_token;
            if page.is_none() {
                break;
            }
        }
        Ok(out)
    }

    async fn has_changes(&self, folder_id: &str) -> Result<bool> {
        let mut guard = self.watch.lock().await;
        let Some(watch) = guard.iter_mut().find(|w| w.root == parse_folder_id(folder_id)) else { return Ok(true) };
        let mut relevant = false;
        loop {
            let req = self.http.get(format!("{API}/changes")).bearer_auth(self.access_token().await?).query(&[
                ("pageToken", watch.page_token.as_str()),
                ("fields", "nextPageToken,newStartPageToken,changes(removed,file(parents,trashed))"),
                ("pageSize", "1000"),
                ("supportsAllDrives", "true"),
                ("includeItemsFromAllDrives", "true"),
            ]);
            let list: ChangeList = check(req.send().await?).await?.json().await?;
            relevant |= list.changes.iter().any(|c| is_relevant(c, &watch.folders));
            match (list.next_page_token, list.new_start_page_token) {
                (Some(next), _) => watch.page_token = next,
                (None, Some(caught_up)) => {
                    watch.page_token = caught_up;
                    break;
                }
                (None, None) => break,
            }
        }
        Ok(relevant)
    }

    async fn download_file(&self, file: &FileMetadata, dest_path: &Path) -> Result<()> {
        let req = match &file.export_mime {
            // Drive caps exports at 10 MB; bigger docs fail with a clear API error. Use exportLinks if that bites.
            Some(mime) => self.http.get(format!("{API}/files/{}/export", file.id)).query(&[("mimeType", mime)]),
            None => self.http.get(format!("{API}/files/{}", file.id)).query(&[("alt", "media"), ("supportsAllDrives", "true")]),
        };
        let mut resp = check(req.bearer_auth(self.access_token().await?).send().await?).await?;
        let mut out = tokio::fs::File::create(dest_path).await?;
        while let Some(chunk) = resp.chunk().await? {
            out.write_all(&chunk).await?;
        }
        out.flush().await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_id_from_url_or_id() {
        assert_eq!(parse_folder_id("1AbC_d-E"), "1AbC_d-E");
        assert_eq!(parse_folder_id(" https://drive.google.com/drive/folders/1AbC_d-E?usp=sharing "), "1AbC_d-E");
        assert_eq!(parse_folder_id("https://drive.google.com/drive/u/0/folders/1AbC_d-E/"), "1AbC_d-E");
    }

    #[test]
    fn error_bodies_become_one_line() {
        assert_eq!(explain(r#"{"error":{"code":401,"message":"Invalid Credentials","status":"UNAUTHENTICATED"}}"#), "Invalid Credentials");
        assert_eq!(explain(r#"{"error":"invalid_grant","error_description":"Token has been expired or revoked."}"#), "invalid_grant: Token has been expired or revoked.");
        assert_eq!(explain("<html>502</html>"), "<html>502</html>");
    }

    #[test]
    fn only_changes_inside_synced_folders_count() {
        let folders = HashSet::from(["root".to_string(), "sub".to_string()]);
        let change = |json: &str| serde_json::from_str::<Change>(json).unwrap();
        assert!(is_relevant(&change(r#"{"file":{"parents":["root"]}}"#), &folders)); // new or edited file
        assert!(is_relevant(&change(r#"{"file":{"parents":["sub"]}}"#), &folders)); // in a subfolder
        assert!(!is_relevant(&change(r#"{"file":{"parents":["elsewhere"]}}"#), &folders));
        assert!(!is_relevant(&change(r#"{"file":{"parents":["root"],"trashed":true}}"#), &folders));
        assert!(!is_relevant(&change(r#"{"removed":true}"#), &folders));
        assert!(!is_relevant(&change(r#"{"file":{}}"#), &folders)); // shared item without parents
    }

    #[test]
    fn export_targets() {
        let doc = "application/vnd.google-apps.document";
        assert_eq!(export_target(doc, ExportFormat::Office).unwrap().1, "docx");
        assert_eq!(export_target(doc, ExportFormat::Pdf).unwrap().1, "pdf");
        assert!(export_target(doc, ExportFormat::Skip).is_none());
        assert!(export_target("application/vnd.google-apps.form", ExportFormat::Pdf).is_none());
    }
}
