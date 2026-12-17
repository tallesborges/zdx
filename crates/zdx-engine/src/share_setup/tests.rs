//! `zdx share setup` against a fake Cloudflare: a wrangler script that keeps
//! the account in a directory (workers with their version tag, buckets with
//! their creation time, secrets) and a local HTTP server that answers like
//! the share Worker, reading the secret the fake wrangler stored. Covers
//! fresh setups, reruns, refusals, failures, and recovery, and that the
//! admin token never appears in argv or output.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use super::*;

const SUBDOMAIN_TARGET: &str = "https://zdx-share.example-sub.workers.dev";
const STATUS_PATH: &str =
    "/api/v1/artifacts/0000000000000000000000000000000000000000000000000000000000000000/share";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Answers like the share Worker.
    Worker,
    /// Something else serves the address (a parked page).
    Foreign,
}

/// Path and Authorization header of every request.
type Requests = Arc<Mutex<Vec<(String, Option<String>)>>>;

struct FakeWorker {
    origin: String,
    mode: Arc<Mutex<Mode>>,
    requests: Requests,
}

impl FakeWorker {
    async fn start(secret: PathBuf) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let mode = Arc::new(Mutex::new(Mode::Worker));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let (task_mode, task_requests) = (Arc::clone(&mode), Arc::clone(&requests));
        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                let mode = *task_mode.lock().unwrap();
                let requests = Arc::clone(&task_requests);
                let secret = secret.clone();
                tokio::spawn(serve(socket, mode, secret, requests));
            }
        });
        Self {
            origin,
            mode,
            requests,
        }
    }

    fn set_mode(&self, mode: Mode) {
        *self.mode.lock().unwrap() = mode;
    }

    fn requests(&self) -> Vec<(String, Option<String>)> {
        self.requests.lock().unwrap().clone()
    }
}

async fn serve(mut socket: tokio::net::TcpStream, mode: Mode, secret: PathBuf, requests: Requests) {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
        let Ok(n) = socket.read(&mut chunk).await else {
            return;
        };
        if n == 0 {
            return;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    let head = String::from_utf8_lossy(&buf).into_owned();
    let path = head
        .split_whitespace()
        .nth(1)
        .unwrap_or_default()
        .to_string();
    let auth = head.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case("authorization")
            .then(|| value.trim().to_string())
    });
    requests.lock().unwrap().push((path.clone(), auth.clone()));
    let private = "Cache-Control: no-store, max-age=0\r\nX-Robots-Tag: noindex, nofollow\r\n";
    let (status, headers, body) = match mode {
        Mode::Foreign => ("200 OK", "", "<html>parked domain</html>".to_string()),
        Mode::Worker if path == "/robots.txt" => (
            "200 OK",
            private,
            "User-agent: *\nDisallow: /\n".to_string(),
        ),
        Mode::Worker if path == STATUS_PATH => match std::fs::read_to_string(&secret) {
            Err(_) => (
                "503 Service Unavailable",
                private,
                r#"{"error":"not_configured","message":"no token"}"#.to_string(),
            ),
            Ok(token) if auth.as_deref() == Some(format!("Bearer {token}").as_str()) => (
                "200 OK",
                private,
                r#"{"share":null,"ended":null}"#.to_string(),
            ),
            Ok(_) => (
                "401 Unauthorized",
                private,
                r#"{"error":"unauthorized","message":"no"}"#.to_string(),
            ),
        },
        Mode::Worker => (
            "404 Not Found",
            private,
            "<h1>This link is not available</h1>".to_string(),
        ),
    };
    let response = format!(
        "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = socket.write_all(response.as_bytes()).await;
    let _ = socket.shutdown().await;
}

const FAKE_WRANGLER: &str = r#"#!/bin/sh
S='@STATE@'
out="$WRANGLER_OUTPUT_FILE_PATH"
printf '%s|%s|ci=%s\n' "${CLOUDFLARE_ACCOUNT_ID:-}" "$*" "${CI:-}" >> "$S/calls.log"
fail() {
  if [ -n "$1" ]; then
    printf '{"type":"command-failed","version":1,"code":%s,"message":"%s"}\n' "$1" "$2" >> "$out"
  else
    printf '{"type":"command-failed","version":1,"message":"%s"}\n' "$2" >> "$out"
  fi
  echo "error: $2" >&2
  exit 1
}
case "$1" in
--version) echo "4.174.0"; exit 0 ;;
whoami)
  if [ -f "$S/logged_in" ]; then
    printf '{"loggedIn":true,"authType":"OAuth Token","email":"user@example.test","accounts":%s}\n' "$(cat "$S/accounts.json")"
    exit 0
  fi
  echo '{"loggedIn":false}'
  fail "" "not logged in" ;;
login)
  [ -f "$S/login_fails" ] && fail "" "login failed"
  touch "$S/logged_in"; echo "Successfully logged in."; exit 0 ;;
deployments)
  [ -f "$S/workers/$4" ] && { echo '[]'; exit 0; }
  fail 10007 "This Worker does not exist on your account." ;;
versions)
  printf '['; i=0
  while IFS= read -r line; do
    kind=${line%%:*}; tag=${line#*:}
    [ $i = 0 ] || printf ','
    i=$((i+1))
    if [ -n "$tag" ]; then
      printf '{"id":"v%s","annotations":{"workers/triggered_by":"%s","workers/tag":"%s"}}' "$i" "$kind" "$tag"
    else
      printf '{"id":"v%s","annotations":{"workers/triggered_by":"%s"}}' "$i" "$kind"
    fi
  done < "$S/workers/$4"
  printf ']\n'; exit 0 ;;
r2)
  [ -f "$S/r2_disabled" ] && fail 10042 "Please enable R2 through the Cloudflare Dashboard."
  case "$2 $3" in
  "bucket info")
    if [ -d "$S/buckets/$4" ]; then
      created=$(cat "$S/buckets/$4/created" 2>/dev/null || echo 2020-01-01T00:00:00Z)
      printf '{"name":"%s","created":"%s","object_count":"0"}\n' "$4" "$created"; exit 0
    fi
    fail 10006 "The specified bucket does not exist." ;;
  "bucket create")
    mkdir -p "$S/buckets/$4"; date -u +%Y-%m-%dT%H:%M:%SZ > "$S/buckets/$4/created"
    echo "Created bucket $4"; exit 0 ;;
  "bucket dev-url")
    if [ -f "$S/buckets/$5/public" ]; then echo "Public access is enabled at 'https://pub-x.r2.dev'."
    else echo "Public access via the r2.dev URL is disabled."; fi
    exit 0 ;;
  "bucket domain")
    if [ -f "$S/buckets/$5/domain" ]; then echo "files.example.test"
    else echo "There are no custom domains connected to this bucket."; fi
    exit 0 ;;
  esac ;;
deploy)
  if [ "$2" = "--dry-run" ]; then
    mkdir -p "$6"; echo "bundle" > "$6/index.js"; echo "--dry-run: exiting now."; exit 0
  fi
  [ -f "$S/deploy_fails" ] && fail "" "$(cat "$S/deploy_fails")"
  [ -f "$S/edit_config" ] && cat "$S/edit_config" >> "$(cat "$S/config_path")"
  cp "$3" "$S/deployed.json"; cp "$(dirname "$3")/index.ts" "$S/deployed-index.ts"
  name=$(sed -n 's/^  "name": "\([^"]*\)".*/\1/p' "$3")
  mkdir -p "$S/workers"; printf 'upload:%s\n' "$5" >> "$S/workers/$name"
  targets=$(sed 's/.*/"&"/' "$S/targets" | paste -sd, -)
  printf '{"type":"deploy","version":1,"worker_name":"%s","targets":[%s]}\n' "$name" "$targets" >> "$out"
  echo "Deployed $name"; exit 0 ;;
secret)
  case "$2" in
  list)
    mkdir -p "$S/secrets/$4"; printf '['; first=1
    for f in "$S/secrets/$4"/*; do
      [ -f "$f" ] || continue
      [ $first = 1 ] || printf ','
      first=0; printf '{"name":"%s","type":"secret_text"}' "$(basename "$f")"
    done
    printf ']\n'; exit 0 ;;
  put)
    [ -f "$S/secret_put_fails" ] && fail 10000 "secret put failed"
    mkdir -p "$S/secrets/$5"; cat > "$S/secrets/$5/$3"
    printf 'secret:\n' >> "$S/workers/$5"
    echo "Success! Uploaded secret $3"; exit 0 ;;
  esac ;;
esac
fail "" "fake wrangler: unexpected arguments"
"#;

struct Harness {
    _dir: tempfile::TempDir,
    cf: PathBuf,
    config_path: PathBuf,
    state_path: PathBuf,
    wrangler: PathBuf,
    worker: FakeWorker,
}

struct ScriptedUi {
    answers: VecDeque<String>,
    transcript: String,
}

impl Ui for ScriptedUi {
    fn say(&mut self, text: &str) {
        self.transcript.push_str(text);
        self.transcript.push('\n');
    }

    fn ask(&mut self, prompt: &str) -> Result<Option<String>> {
        self.transcript.push_str(prompt);
        self.transcript.push_str(" > ");
        let answer = self.answers.pop_front();
        self.transcript
            .push_str(answer.as_deref().unwrap_or("<closed>"));
        self.transcript.push('\n');
        Ok(answer)
    }
}

#[allow(clippy::unnecessary_wraps)] // the lookup's signature
fn in_use(_: &str) -> Result<HostLookup> {
    Ok(HostLookup::InUse)
}

#[allow(clippy::unnecessary_wraps)] // the lookup's signature
fn free(_: &str) -> Result<HostLookup> {
    Ok(HostLookup::Free)
}

fn options() -> Options {
    Options {
        account: None,
        address: None,
        worker: None,
        bucket: None,
        yes: false,
        replace_config: false,
        rotate_token: false,
        dry_run: false,
        wait: Duration::from_secs(2),
    }
}

fn yes() -> Options {
    Options {
        yes: true,
        ..options()
    }
}

fn custom_domain() -> Options {
    Options {
        address: Some(Address::CustomDomain("share.example.test".into())),
        ..yes()
    }
}

impl Harness {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let cf = base.join("cloudflare");
        std::fs::create_dir_all(cf.join("workers")).unwrap();
        std::fs::create_dir_all(cf.join("buckets")).unwrap();
        std::fs::write(cf.join("logged_in"), "").unwrap();
        std::fs::write(
            cf.join("accounts.json"),
            r#"[{"id":"0123456789abcdef0123456789abcdef","name":"Example Account"}]"#,
        )
        .unwrap();
        std::fs::write(
            cf.join("targets"),
            format!("{SUBDOMAIN_TARGET}\nschedule: 17 3 * * *\n"),
        )
        .unwrap();
        let wrangler = base.join("fake-wrangler");
        std::fs::write(
            &wrangler,
            FAKE_WRANGLER.replace("@STATE@", &cf.display().to_string()),
        )
        .unwrap();
        let zdx_home = base.join("zdx-home");
        std::fs::create_dir_all(&zdx_home).unwrap();
        let config_path = zdx_home.join("config.toml");
        std::fs::write(cf.join("config_path"), config_path.display().to_string()).unwrap();
        let worker =
            FakeWorker::start(cf.join("secrets").join(DEFAULT_WORKER).join(ADMIN_SECRET)).await;
        Self {
            _dir: dir,
            cf,
            config_path,
            state_path: zdx_home.join("state").join("share-setup.json"),
            wrangler,
            worker,
        }
    }

    async fn run_with(
        &self,
        options: &Options,
        answers: &[&str],
        lookup: &(dyn Fn(&str) -> Result<HostLookup> + Sync),
        terminal: bool,
    ) -> (Result<()>, String) {
        let env = Environment {
            config_path: self.config_path.clone(),
            state_path: self.state_path.clone(),
            worker_source: zdx_assets::SHARE_WORKER_SOURCE,
            wrangler: WranglerCommand::shell_script(&self.wrangler),
            lookup_host: lookup,
            checks: Checks::connecting_to(&self.worker.origin, Duration::from_millis(50)).unwrap(),
            inherit_stdio: false,
            terminal,
        };
        let mut ui = ScriptedUi {
            answers: answers.iter().map(ToString::to_string).collect(),
            transcript: String::new(),
        };
        let result = run(options, env, &mut ui).await;
        (result, ui.transcript)
    }

    async fn run(&self, options: &Options, answers: &[&str]) -> (Result<()>, String) {
        self.run_with(options, answers, &free, true).await
    }

    async fn error(&self, options: &Options) -> String {
        format!("{:#}", self.run(options, &[]).await.0.unwrap_err())
    }

    fn calls(&self) -> String {
        std::fs::read_to_string(self.cf.join("calls.log")).unwrap_or_default()
    }

    fn reset_calls(&self) {
        let _ = std::fs::remove_file(self.cf.join("calls.log"));
    }

    fn secret_path(&self) -> PathBuf {
        self.cf
            .join("secrets")
            .join(DEFAULT_WORKER)
            .join(ADMIN_SECRET)
    }

    fn secret(&self) -> Option<String> {
        std::fs::read_to_string(self.secret_path()).ok()
    }

    fn flag(&self, name: &str) {
        std::fs::write(self.cf.join(name), "").unwrap();
    }

    fn config_text(&self) -> String {
        std::fs::read_to_string(&self.config_path).unwrap()
    }

    fn share(&self) -> toml::Value {
        let config: toml::Value = toml::from_str(&self.config_text()).unwrap();
        config["telegram"]["share"].clone()
    }

    fn state(&self) -> SetupState {
        state::load(&self.state_path).unwrap().unwrap()
    }

    fn edit_state(&self, edit: impl FnOnce(&mut SetupState)) {
        let mut state = self.state();
        edit(&mut state);
        state::save(&self.state_path, &state).unwrap();
    }
}

/// No mutating wrangler call happened.
fn assert_no_changes(calls: &str) {
    for mutation in ["bucket create", "deploy --config", "secret put", "|login"] {
        assert!(
            !calls.contains(mutation),
            "unexpected `{mutation}` in:\n{calls}"
        );
    }
}

/// The token is in neither argv, the transcript, nor the error.
fn assert_secret_hidden(harness: &Harness, transcript: &str, error: Option<&anyhow::Error>) {
    let Some(token) = harness.secret() else {
        return;
    };
    assert!(!harness.calls().contains(&token), "token in wrangler argv");
    assert!(
        !transcript.contains(&token),
        "token in output:\n{transcript}"
    );
    if let Some(error) = error {
        assert!(!format!("{error:#}").contains(&token), "token in error");
    }
}

#[tokio::test]
async fn fresh_setup_on_workers_dev_creates_everything_and_keeps_other_settings() {
    let h = Harness::new().await;
    let original = "# my settings\nmodel = \"example:model\"\n\n[telegram]\nbot_token = \"123:abc\"  # keep me\nallowlist_user_ids = [7]\n";
    std::fs::write(&h.config_path, original).unwrap();

    let (result, transcript) = h.run(&options(), &["", "y"]).await;
    result.unwrap();

    let calls = h.calls();
    assert!(calls.contains("|r2 bucket create zdx-shares"), "{calls}");
    assert!(
        calls.contains("0123456789abcdef0123456789abcdef|deploy --config"),
        "account passed: {calls}"
    );
    let state = h.state();
    assert!(
        calls.contains(&format!(
            "--tag {} --message zdx share setup",
            state.setup_id
        )),
        "the deploy is tagged: {calls}"
    );
    assert!(
        calls.contains("secret put ADMIN_TOKEN --name zdx-share"),
        "{calls}"
    );
    assert!(
        calls.lines().all(|line| line.ends_with("|ci=false")),
        "wrangler always runs with CI=false: {calls}"
    );

    let deployed: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(h.cf.join("deployed.json")).unwrap())
            .unwrap();
    assert_eq!(deployed["name"], "zdx-share");
    assert_eq!(deployed["workers_dev"], true);
    assert_eq!(deployed["preview_urls"], false);
    assert_eq!(deployed["observability"]["enabled"], false);
    assert_eq!(deployed["triggers"]["crons"][0], "17 3 * * *");
    assert_eq!(deployed["r2_buckets"][0]["binding"], "SHARES");
    assert_eq!(deployed["r2_buckets"][0]["bucket_name"], "zdx-shares");
    assert_eq!(
        std::fs::read_to_string(h.cf.join("deployed-index.ts")).unwrap(),
        zdx_assets::SHARE_WORKER_SOURCE
    );

    let share = h.share();
    let token = h.secret().unwrap();
    assert_eq!(token.len(), 43);
    assert_eq!(share["enabled"].as_bool(), Some(true));
    assert_eq!(share["base_url"].as_str(), Some(SUBDOMAIN_TARGET));
    assert_eq!(share["admin_token"].as_str(), Some(token.as_str()));
    let text = h.config_text();
    assert!(
        text.starts_with(original),
        "other settings changed:\n{text}"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        for path in [&h.config_path, &h.state_path] {
            let mode = std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "{}", path.display());
        }
    }

    assert!(state.completed_at.is_some());
    assert!(state.pending_admin_token.is_none());
    assert!(state.bucket_created.is_some());
    assert_eq!(state.base_url.as_deref(), Some(SUBDOMAIN_TARGET));
    assert!(
        transcript.contains("zdx service restart bot --queue"),
        "{transcript}"
    );
    assert!(
        transcript.contains("Plan (nothing has changed yet)"),
        "{transcript}"
    );
    assert!(
        h.worker
            .requests()
            .iter()
            .all(|(path, auth)| auth.is_none() || path == STATUS_PATH),
        "the token goes only to the admin status route"
    );
    assert_secret_hidden(&h, &transcript, None);
}

#[tokio::test]
async fn rerun_updates_the_worker_and_keeps_bucket_token_and_config() {
    let h = Harness::new().await;
    h.run(&yes(), &[]).await.0.unwrap();
    let token = h.secret().unwrap();
    let config = h.config_text();
    h.reset_calls();

    let (result, transcript) = h.run(&yes(), &[]).await;
    result.unwrap();
    let calls = h.calls();
    assert!(!calls.contains("bucket create"), "{calls}");
    assert!(!calls.contains("secret put"), "{calls}");
    assert!(
        calls.contains("deploy --config"),
        "the Worker code is updated: {calls}"
    );
    assert_eq!(h.secret().unwrap(), token);
    assert_eq!(h.config_text(), config);
    assert!(
        transcript.contains("update it to the Worker of this zdx version"),
        "{transcript}"
    );
    assert!(
        transcript.contains("keep the current token"),
        "{transcript}"
    );
    assert!(
        transcript.contains("already has these settings"),
        "{transcript}"
    );
}

#[tokio::test]
async fn custom_domain_is_attached_with_its_public_origin() {
    let h = Harness::new().await;
    std::fs::write(
        h.cf.join("targets"),
        "share.example.test (custom domain)\nschedule: 17 3 * * *\n",
    )
    .unwrap();
    let (result, transcript) = h.run(&custom_domain(), &[]).await;
    result.unwrap();
    let deployed: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(h.cf.join("deployed.json")).unwrap())
            .unwrap();
    assert_eq!(deployed["workers_dev"], false);
    assert_eq!(deployed["routes"][0]["pattern"], "share.example.test");
    assert_eq!(deployed["routes"][0]["custom_domain"], true);
    assert_eq!(
        deployed["vars"]["PUBLIC_ORIGIN"],
        "https://share.example.test"
    );
    assert_eq!(
        h.share()["base_url"].as_str(),
        Some("https://share.example.test")
    );
    assert_secret_hidden(&h, &transcript, None);

    // The rerun skips the DNS check: the hostname is now this setup's own.
    h.run_with(&custom_domain(), &[], &in_use, true)
        .await
        .0
        .unwrap();
}

#[tokio::test]
async fn custom_domain_needs_a_terminal_and_a_free_hostname() {
    let h = Harness::new().await;
    let (result, _) = h.run_with(&custom_domain(), &[], &free, false).await;
    let error = format!("{:#}", result.unwrap_err());
    assert!(error.contains("needs a terminal"), "{error}");
    assert!(error.contains("--workers-dev"), "{error}");

    let (result, _) = h.run_with(&custom_domain(), &[], &in_use, true).await;
    let error = format!("{:#}", result.unwrap_err());
    assert!(error.contains("already has DNS records"), "{error}");
    assert_no_changes(&h.calls());
    assert!(!h.state_path.exists());
    assert!(!h.config_path.exists());
}

#[tokio::test]
async fn existing_worker_or_bucket_of_someone_else_is_refused() {
    let h = Harness::new().await;
    std::fs::write(h.cf.join("workers").join("zdx-share"), "").unwrap();
    let error = h.error(&yes()).await;
    assert!(
        error.contains("A Worker named zdx-share already exists"),
        "{error}"
    );
    assert_no_changes(&h.calls());

    std::fs::remove_file(h.cf.join("workers").join("zdx-share")).unwrap();
    std::fs::create_dir_all(h.cf.join("buckets").join("zdx-shares")).unwrap();
    let error = h.error(&yes()).await;
    assert!(
        error.contains("An R2 bucket named zdx-shares already exists"),
        "{error}"
    );
    assert_no_changes(&h.calls());
    assert!(!h.state_path.exists());
}

#[tokio::test]
async fn resources_replaced_after_setup_are_not_adopted() {
    let h = Harness::new().await;
    h.run(&yes(), &[]).await.0.unwrap();
    let worker = h.cf.join("workers").join("zdx-share");
    let ours = std::fs::read_to_string(&worker).unwrap();

    // Someone deployed their own code to the Worker after setup.
    std::fs::write(&worker, format!("{ours}upload:\n")).unwrap();
    h.reset_calls();
    let error = h.error(&yes()).await;
    assert!(
        error.contains("its current code is not what this setup deployed"),
        "{error}"
    );
    assert_no_changes(&h.calls());

    // Someone recreated the Worker: no version carries setup's tag.
    std::fs::write(&worker, "upload:\n").unwrap();
    let error = h.error(&yes()).await;
    assert!(
        error.contains("its current code is not what this setup deployed"),
        "{error}"
    );

    // Someone recreated the bucket: its creation time is not the recorded one.
    std::fs::write(&worker, &ours).unwrap();
    std::fs::write(
        h.cf.join("buckets").join("zdx-shares").join("created"),
        "2031-01-01T00:00:00Z",
    )
    .unwrap();
    let error = h.error(&yes()).await;
    assert!(
        error.contains("An R2 bucket named zdx-shares already exists"),
        "{error}"
    );
    assert_no_changes(&h.calls());
}

#[tokio::test]
async fn a_bucket_whose_creation_time_was_not_recorded_is_not_claimed() {
    let h = Harness::new().await;
    std::fs::write(h.cf.join("deploy_fails"), "Could not reach the API").unwrap();
    assert!(h.error(&yes()).await.contains("Could not reach the API"));
    std::fs::remove_file(h.cf.join("deploy_fails")).unwrap();
    assert!(
        h.state().bucket_created.is_some(),
        "recorded after the create"
    );

    // The run stopped after the create, before it read the time.
    h.edit_state(|s| s.bucket_created = None);
    h.reset_calls();
    let error = h.error(&yes()).await;
    assert!(
        error.contains("did not record which bucket it made"),
        "{error}"
    );
    assert_no_changes(&h.calls());
}

#[tokio::test]
async fn existing_share_config_is_kept_unless_replace_config() {
    let h = Harness::new().await;
    let original = "[telegram]\nbot_token = \"123:abc\"\n\n[telegram.share]\nenabled = true\nadmin_token = \"maintainer-token-0123456789abcdef0123456789\"\n";
    std::fs::write(&h.config_path, original).unwrap();

    let error = h.error(&yes()).await;
    assert!(
        error.contains("already has [telegram.share] (enabled, base_url https://share.zdx.dev)"),
        "{error}"
    );
    assert!(error.contains("--replace-config"), "{error}");
    assert!(!error.contains("maintainer-token"), "{error}");
    assert_eq!(h.config_text(), original);
    assert!(h.calls().is_empty(), "no wrangler call: {}", h.calls());

    let replace = Options {
        replace_config: true,
        ..yes()
    };
    let (result, transcript) = h.run(&replace, &[]).await;
    result.unwrap();
    assert_eq!(h.share()["base_url"].as_str(), Some(SUBDOMAIN_TARGET));
    let backup = std::fs::read_dir(h.config_path.parent().unwrap())
        .unwrap()
        .filter_map(Result::ok)
        .find(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with("config.toml.before-share-setup-")
        })
        .expect("a backup of the replaced config");
    assert_eq!(std::fs::read_to_string(backup.path()).unwrap(), original);
    assert!(!transcript.contains("maintainer-token"), "{transcript}");
}

#[tokio::test]
async fn a_disabled_share_table_is_also_left_alone() {
    let h = Harness::new().await;
    let original = "[telegram.share]\nenabled = false\nbase_url = \"https://share.example.org\"\n";
    std::fs::write(&h.config_path, original).unwrap();
    let error = h.error(&yes()).await;
    assert!(
        error.contains("(disabled, base_url https://share.example.org)"),
        "{error}"
    );
    assert_eq!(h.config_text(), original);
}

#[tokio::test]
async fn malformed_config_is_reported_by_line_without_its_text() {
    let h = Harness::new().await;
    std::fs::write(
        &h.config_path,
        "model = \"a\"\n[telegram.share]\nadmin_token = \"secret-0123456789abcdef-unterminated\n",
    )
    .unwrap();
    let error = h.error(&yes()).await;
    assert!(error.contains("does not parse as TOML (line 3)"), "{error}");
    assert!(!error.contains("secret-0123"), "{error}");
    assert!(h.calls().is_empty());
}

#[tokio::test]
async fn account_without_r2_stops_with_instructions_and_changes_nothing() {
    let h = Harness::new().await;
    h.flag("r2_disabled");
    let error = h.error(&yes()).await;
    assert!(error.contains("R2 is not turned on"), "{error}");
    assert!(error.contains("does not turn on paid services"), "{error}");
    assert_no_changes(&h.calls());
    assert!(!h.state_path.exists());
}

#[tokio::test]
async fn failed_deploy_is_finished_by_a_rerun_with_the_same_token() {
    let h = Harness::new().await;
    std::fs::write(h.cf.join("deploy_fails"), "Could not reach the API").unwrap();
    let error = h.error(&yes()).await;
    assert!(error.contains("Could not reach the API"), "{error}");
    assert!(!h.config_path.exists(), "config untouched");
    let pending = h
        .state()
        .pending_admin_token
        .expect("token saved before it is sent");

    std::fs::remove_file(h.cf.join("deploy_fails")).unwrap();
    h.reset_calls();
    let (result, transcript) = h.run(&yes(), &[]).await;
    result.unwrap();
    assert!(!h.calls().contains("bucket create"), "the bucket is reused");
    assert!(
        transcript.contains("use the token the last run made"),
        "{transcript}"
    );
    assert_eq!(h.secret().as_deref(), Some(pending.expose()));
    assert_eq!(h.share()["admin_token"].as_str(), Some(pending.expose()));
    assert!(h.state().pending_admin_token.is_none());
}

#[tokio::test]
async fn failed_secret_put_reports_only_the_code() {
    let h = Harness::new().await;
    h.flag("secret_put_fails");
    let error = h.error(&yes()).await;
    assert!(
        error.contains(
            "Setting the ADMIN_TOKEN secret of zdx-share failed (Cloudflare error 10000)"
        ),
        "{error}"
    );
    assert!(!error.contains("secret put failed"), "{error}");
    assert!(h.state().pending_token_sent);
    std::fs::remove_file(h.cf.join("secret_put_fails")).unwrap();
    h.run(&yes(), &[]).await.0.unwrap();
}

#[tokio::test]
async fn token_goes_only_to_an_address_that_answers_as_the_worker() {
    let h = Harness::new().await;
    h.worker.set_mode(Mode::Foreign);
    let short = Options {
        wait: Duration::from_millis(300),
        ..yes()
    };
    let (result, transcript) = h.run(&short, &[]).await;
    let error = result.unwrap_err();
    let text = format!("{error:#}");
    assert!(
        text.contains("did not answer as the share Worker"),
        "{text}"
    );
    assert!(text.contains("Run `zdx share setup` again"), "{text}");
    assert!(
        h.worker.requests().iter().all(|(_, auth)| auth.is_none()),
        "a token was sent to an address that is not the share Worker"
    );
    assert!(!h.config_path.exists(), "config untouched");
    assert_secret_hidden(&h, &transcript, Some(&error));

    h.worker.set_mode(Mode::Worker);
    h.run(&yes(), &[]).await.0.unwrap();
    assert_eq!(h.share()["admin_token"].as_str(), h.secret().as_deref());
}

#[tokio::test]
async fn a_changed_worker_token_needs_rotate_token() {
    let h = Harness::new().await;
    h.run(&yes(), &[]).await.0.unwrap();
    let config = h.config_text();
    std::fs::write(
        h.secret_path(),
        "someone-else-0123456789abcdef0123456789abc",
    )
    .unwrap();
    h.reset_calls();

    let error = h.error(&yes()).await;
    assert!(error.contains("--rotate-token"), "{error}");
    assert!(!h.calls().contains("secret put"), "no silent rotation");
    assert_eq!(h.config_text(), config);

    let rotate = Options {
        rotate_token: true,
        ..yes()
    };
    let (result, transcript) = h.run(&rotate, &[]).await;
    result.unwrap();
    let rotated = h.secret().unwrap();
    assert_ne!(rotated, "someone-else-0123456789abcdef0123456789abc");
    assert_eq!(h.share()["admin_token"].as_str(), Some(rotated.as_str()));
    assert!(
        transcript.contains("the old token stops working"),
        "{transcript}"
    );
    assert_secret_hidden(&h, &transcript, None);
}

#[tokio::test]
async fn an_interrupted_rotation_is_finished_with_its_token() {
    let h = Harness::new().await;
    h.run(&yes(), &[]).await.0.unwrap();
    let old = h.secret().unwrap();

    // The new token reaches the Worker, then the live check never passes.
    h.worker.set_mode(Mode::Foreign);
    let rotate = Options {
        rotate_token: true,
        wait: Duration::from_millis(300),
        ..yes()
    };
    let _ = h.run(&rotate, &[]).await.0.unwrap_err();
    let state = h.state();
    let pending = state.pending_admin_token.clone().unwrap();
    assert!(state.pending_token_sent);
    assert_eq!(h.share()["admin_token"].as_str(), Some(old.as_str()));

    h.worker.set_mode(Mode::Worker);
    h.reset_calls();
    let (result, transcript) = h.run(&yes(), &[]).await;
    result.unwrap();
    assert!(
        transcript.contains("finish setting the token the last run made"),
        "{transcript}"
    );
    assert!(
        !h.calls().contains("secret put"),
        "the Worker already has it"
    );
    assert_eq!(h.secret().as_deref(), Some(pending.expose()));
    assert_eq!(h.share()["admin_token"].as_str(), Some(pending.expose()));
}

#[tokio::test]
async fn a_rotation_whose_put_failed_is_finished_by_the_next_run() {
    let h = Harness::new().await;
    h.run(&yes(), &[]).await.0.unwrap();
    let old = h.secret().unwrap();
    h.flag("secret_put_fails");
    let rotate = Options {
        rotate_token: true,
        ..yes()
    };
    let _ = h.run(&rotate, &[]).await.0.unwrap_err();
    let pending = h.state().pending_admin_token.clone().unwrap();
    assert_eq!(h.secret().as_deref(), Some(old.as_str()));
    std::fs::remove_file(h.cf.join("secret_put_fails")).unwrap();

    h.run(&yes(), &[]).await.0.unwrap();
    assert_eq!(h.secret().as_deref(), Some(pending.expose()));
    assert_eq!(h.share()["admin_token"].as_str(), Some(pending.expose()));
}

#[tokio::test]
async fn an_unfinished_token_never_replaces_a_token_someone_else_set() {
    let h = Harness::new().await;
    h.run(&yes(), &[]).await.0.unwrap();
    h.flag("secret_put_fails");
    let rotate = Options {
        rotate_token: true,
        ..yes()
    };
    let _ = h.run(&rotate, &[]).await.0.unwrap_err();
    std::fs::remove_file(h.cf.join("secret_put_fails")).unwrap();
    // Meanwhile an administrator set a token of their own on the Worker.
    std::fs::write(
        h.secret_path(),
        "someone-else-0123456789abcdef0123456789abc",
    )
    .unwrap();
    let config = h.config_text();
    h.reset_calls();
    let error = h.error(&yes()).await;
    assert!(error.contains("--rotate-token"), "{error}");
    assert!(!h.calls().contains("secret put"), "no silent rotation");
    assert_eq!(
        h.secret().as_deref(),
        Some("someone-else-0123456789abcdef0123456789abc")
    );
    assert_eq!(h.config_text(), config);
}

#[tokio::test]
async fn an_unfinished_rotation_is_not_set_over_a_token_and_config_changed_since() {
    let h = Harness::new().await;
    h.run(&yes(), &[]).await.0.unwrap();
    let old = h.secret().unwrap();
    h.flag("secret_put_fails");
    let rotate = Options {
        rotate_token: true,
        ..yes()
    };
    let _ = h.run(&rotate, &[]).await.0.unwrap_err();
    std::fs::remove_file(h.cf.join("secret_put_fails")).unwrap();
    // An administrator replaced the token on the Worker and in the config.
    let theirs = "administrator-0123456789abcdef0123456789ab";
    std::fs::write(h.secret_path(), theirs).unwrap();
    let config = h.config_text().replace(&old, theirs);
    std::fs::write(&h.config_path, &config).unwrap();
    h.reset_calls();

    let error = h.error(&yes()).await;
    assert!(
        error.contains("changed since the last run of setup"),
        "{error}"
    );
    assert!(!h.calls().contains("secret put"), "no silent rotation");
    assert_eq!(h.secret().as_deref(), Some(theirs));
    assert_eq!(h.config_text(), config);
}

#[tokio::test]
async fn rotating_again_finishes_the_unfinished_rotation() {
    let h = Harness::new().await;
    h.run(&yes(), &[]).await.0.unwrap();
    h.worker.set_mode(Mode::Foreign);
    let rotate = Options {
        rotate_token: true,
        wait: Duration::from_millis(300),
        ..yes()
    };
    let _ = h.run(&rotate, &[]).await.0.unwrap_err();
    let first = h.state().pending_admin_token.unwrap();

    h.worker.set_mode(Mode::Worker);
    let (result, transcript) = h
        .run(
            &Options {
                rotate_token: true,
                ..yes()
            },
            &[],
        )
        .await;
    result.unwrap();
    assert!(
        transcript.contains("the new token the last run made"),
        "{transcript}"
    );
    assert_eq!(h.secret().as_deref(), Some(first.expose()));
    assert_eq!(h.share()["admin_token"].as_str(), Some(first.expose()));
}

#[tokio::test]
async fn config_written_by_a_run_that_stopped_after_is_recognized() {
    let h = Harness::new().await;
    h.run(&yes(), &[]).await.0.unwrap();
    let token = h.secret().unwrap();
    h.edit_state(|s| {
        s.completed_at = None;
        s.pending_admin_token = AdminToken::from_config(&token);
    });
    // A rerun that stops early keeps what recognizes the config.
    std::fs::write(h.cf.join("deploy_fails"), "Could not reach the API").unwrap();
    assert!(h.error(&yes()).await.contains("Could not reach the API"));
    std::fs::remove_file(h.cf.join("deploy_fails")).unwrap();
    assert!(h.state().pending_admin_token.is_some());

    h.run(&yes(), &[]).await.0.unwrap();
    assert_eq!(h.share()["admin_token"].as_str(), Some(token.as_str()));
    assert!(h.state().pending_admin_token.is_none());
}

#[tokio::test]
async fn config_changed_while_setup_ran_is_not_overwritten() {
    let h = Harness::new().await;
    std::fs::write(
        h.cf.join("edit_config"),
        "\n[telegram.share]\nenabled = true\nbase_url = \"https://share.example.org\"\n",
    )
    .unwrap();
    let error = h.error(&yes()).await;
    assert!(error.contains("changed while setup ran"), "{error}");
    assert!(
        h.config_text().contains("https://share.example.org"),
        "kept the other edit"
    );
}

#[tokio::test]
async fn one_setup_runs_at_a_time() {
    let h = Harness::new().await;
    std::fs::create_dir_all(h.state_path.parent().unwrap()).unwrap();
    let held = std::fs::File::create(h.state_path.with_file_name("share-setup.lock")).unwrap();
    held.lock().unwrap();
    let error = h.error(&yes()).await;
    assert!(
        error.contains("Another `zdx share setup` is running"),
        "{error}"
    );
    assert!(h.calls().is_empty());
}

#[tokio::test]
async fn login_needs_a_terminal() {
    let h = Harness::new().await;
    std::fs::remove_file(h.cf.join("logged_in")).unwrap();
    let (result, _) = h.run_with(&yes(), &[], &free, false).await;
    let error = format!("{:#}", result.unwrap_err());
    assert!(error.contains("Not logged in to Cloudflare"), "{error}");
    assert!(error.contains("wrangler@4.174.0 login"), "{error}");
    assert_no_changes(&h.calls());
}

#[tokio::test]
async fn login_runs_when_needed_and_accounts_are_chosen() {
    let h = Harness::new().await;
    std::fs::remove_file(h.cf.join("logged_in")).unwrap();
    std::fs::write(
        h.cf.join("accounts.json"),
        r#"[{"id":"aaaa","name":"First"},{"id":"bbbb","name":"Second"}]"#,
    )
    .unwrap();
    let (result, transcript) = h.run(&options(), &["y", "9", "2", "1", "y"]).await;
    result.unwrap();
    let calls = h.calls();
    assert!(calls.contains("|login"), "{calls}");
    assert!(calls.contains("bbbb|deploy --config"), "{calls}");
    assert!(
        transcript.contains("Enter one of the numbers above."),
        "{transcript}"
    );
    assert_eq!(h.state().account_id, "bbbb");
}

#[tokio::test]
async fn accounts_need_a_clear_choice() {
    let h = Harness::new().await;
    std::fs::write(
        h.cf.join("accounts.json"),
        r#"[{"id":"aaaa","name":"Team"},{"id":"bbbb","name":"team"}]"#,
    )
    .unwrap();
    let error = format!("{:#}", h.run(&options(), &[]).await.0.unwrap_err());
    assert!(error.contains("Pass --account <ID>"), "{error}");
    let error = h.error(&yes()).await;
    assert!(
        error.contains("several accounts. Pass --account <ID>"),
        "{error}"
    );
    let by_name = Options {
        account: Some("TEAM".into()),
        ..yes()
    };
    let error = h.error(&by_name).await;
    assert!(error.contains("Several accounts are named TEAM"), "{error}");
    assert_no_changes(&h.calls());

    let by_id = Options {
        account: Some("bbbb".into()),
        ..yes()
    };
    h.run(&by_id, &[]).await.0.unwrap();
    assert_eq!(h.state().account_id, "bbbb");
}

#[tokio::test]
async fn missing_answers_name_the_flag_and_change_nothing() {
    let h = Harness::new().await;
    let opts = Options {
        address: Some(Address::WorkersDev),
        ..options()
    };
    let error = format!("{:#}", h.run(&opts, &[]).await.0.unwrap_err());
    assert!(error.contains("Pass --yes"), "{error}");
    let (result, _) = h.run(&opts, &["n"]).await;
    assert!(format!("{:#}", result.unwrap_err()).contains("Nothing was changed"));
    assert_no_changes(&h.calls());
    assert!(!h.state_path.exists());
}

#[tokio::test]
async fn another_setup_on_this_machine_is_not_replaced() {
    let h = Harness::new().await;
    h.run(&yes(), &[]).await.0.unwrap();
    h.reset_calls();
    let other = Options {
        worker: Some("other-share".into()),
        ..yes()
    };
    let error = h.error(&other).await;
    assert!(
        error.contains("This machine already set up sharing as Worker zdx-share"),
        "{error}"
    );
    assert!(error.contains("share-setup.json"), "{error}");
    assert_no_changes(&h.calls());
}

#[tokio::test]
async fn bucket_reachable_without_the_worker_is_refused() {
    let h = Harness::new().await;
    h.run(&yes(), &[]).await.0.unwrap();
    std::fs::write(h.cf.join("buckets").join("zdx-shares").join("public"), "").unwrap();
    h.reset_calls();
    let error = h.error(&yes()).await;
    assert!(error.contains("reachable without the Worker"), "{error}");
    assert!(error.contains("r2.dev URL is on"), "{error}");
    assert_no_changes(&h.calls());
}

#[tokio::test]
async fn dry_run_builds_locally_and_contacts_no_api() {
    let h = Harness::new().await;
    let opts = Options {
        dry_run: true,
        address: Some(Address::CustomDomain("share.example.test".into())),
        ..options()
    };
    let (result, transcript) = h.run_with(&opts, &[], &in_use, false).await;
    result.unwrap();
    let calls = h.calls();
    let commands: Vec<String> = calls
        .lines()
        .map(|line| {
            let args = line.split('|').nth(1).unwrap_or_default();
            args.split(' ').take(2).collect::<Vec<_>>().join(" ")
        })
        .collect();
    assert_eq!(commands, vec!["--version", "deploy --dry-run"], "{calls}");
    assert!(transcript.contains("would refuse it"), "{transcript}");
    assert!(transcript.contains("needs a terminal"), "{transcript}");
    assert!(
        transcript.contains("nothing was sent to Cloudflare"),
        "{transcript}"
    );
    assert!(!h.state_path.exists());
    assert!(!h.config_path.exists());
}

#[test]
fn hostnames_are_checked() {
    assert_eq!(
        normalize_hostname(" https://Share.Example.com/ ").unwrap(),
        "share.example.com"
    );
    for bad in [
        "example",
        "*.example.com",
        "share.example.com:8443",
        "share.example.com/path",
        "-bad.example.com",
        "10.0.0.1",
        "x.workers.dev",
        "files.r2.dev",
    ] {
        assert!(normalize_hostname(bad).is_err(), "{bad}");
    }
}

#[test]
fn workers_dev_target_must_be_the_workers_own() {
    let ok = served_address(
        &Address::WorkersDev,
        "zdx-share",
        &[SUBDOMAIN_TARGET.to_string()],
    )
    .unwrap();
    assert_eq!(ok, SUBDOMAIN_TARGET);
    for wrong in [
        "https://evil.example.com",
        "https://other.example-sub.workers.dev",
        "http://zdx-share.example-sub.workers.dev",
        "https://zdx-share.a.b.workers.dev",
    ] {
        assert!(
            served_address(&Address::WorkersDev, "zdx-share", &[wrong.to_string()]).is_err(),
            "{wrong}"
        );
    }
    let custom = Address::CustomDomain("share.example.com".into());
    assert!(
        served_address(
            &custom,
            "zdx-share",
            &["share.example.com (custom domain)".to_string()]
        )
        .is_ok()
    );
    assert!(
        served_address(
            &custom,
            "zdx-share",
            &["other.example.com (custom domain)".to_string()]
        )
        .is_err()
    );
    assert!(served_address(&custom, "zdx-share", &["schedule: 17 3 * * *".to_string()]).is_err());
}

#[test]
fn admin_token_debug_is_redacted() {
    let token = AdminToken::generate().unwrap();
    assert_eq!(token.expose().len(), 43);
    assert!(!format!("{token:?}").contains(token.expose()));
    assert_ne!(token, AdminToken::generate().unwrap());
}

#[cfg(unix)]
#[test]
fn config_symlinks_are_written_through_and_dangling_ones_refused() {
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("dotfiles-config.toml");
    std::fs::write(&real, "model = \"example:model\"\n").unwrap();
    let link = dir.path().join("config.toml");
    symlink(&real, &link).unwrap();
    let share = TelegramShareConfig {
        enabled: true,
        base_url: "https://share.example.com".into(),
        admin_token: Some("t".repeat(43)),
    };
    config_file::save_share(&link, &share).unwrap();
    assert!(
        std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    let text = std::fs::read_to_string(&link).unwrap();
    assert!(text.starts_with("model = \"example:model\"\n"), "{text}");
    assert!(text.contains("[telegram.share]"), "{text}");

    let dangling = dir.path().join("dangling.toml");
    symlink(dir.path().join("missing.toml"), &dangling).unwrap();
    let error = format!("{:#}", config_file::check_editable(&dangling).unwrap_err());
    assert!(
        error.contains("symlink to a file that does not exist"),
        "{error}"
    );
    assert!(config_file::save_share(&dangling, &share).is_err());
    assert!(
        std::fs::symlink_metadata(&dangling)
            .unwrap()
            .file_type()
            .is_symlink()
    );
}

#[test]
fn inline_telegram_table_is_refused_before_any_change() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "telegram = { bot_token = \"x\" }\n").unwrap();
    let error = format!("{:#}", config_file::check_editable(&path).unwrap_err());
    assert!(
        error.contains("not written as a [telegram] table"),
        "{error}"
    );
}
