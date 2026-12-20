//! Drives the built desktop app through WebDriver (tauri-driver and
//! WebKitWebDriver) against the disposable Dovecot IMAP and SMTP server from
//! tools/mail-test. Each test gets its own home directory, D-Bus session and
//! gnome-keyring. Nothing replaces the app's frontend, native commands, engine,
//! encrypted store or keyring access; only the mail server is a test double.
//! Run through tools/native-e2e/run.sh.
#![cfg(target_os = "linux")]

use std::fs::File;
use std::io::Read;
use std::net::{TcpListener, TcpStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use fantoccini::elements::Element;
use fantoccini::{Client, ClientBuilder, Locator};

type R<T = ()> = Result<T, String>;

const ADDRESS: &str = "mail@pigeon.test";
/// Synthetic credential for the isolated disposable server, never a real account.
const PASSWORD: &str = "pigeon-test-only";
const KEYRING_PASSWORD: &str = "throwaway-test-keyring";
const DATA_DIR: &str = ".local/share/uk.co.kylescudder.pigeon";
const WAIT: Duration = Duration::from_secs(30);
/// WebDriver key codes: Control, then Null to release it, then Backspace.
const SELECT_ALL_AND_DELETE: &str = "\u{E009}a\u{E000}\u{E003}";

fn app_path() -> String {
    std::env::var("PIGEON_E2E_APP").expect("PIGEON_E2E_APP must point at the built app")
}

fn evidence_dir() -> PathBuf {
    let dir = std::env::var_os("PIGEON_E2E_EVIDENCE")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../evidence/native-e2e"));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn err(error: impl std::fmt::Display) -> String {
    error.to_string()
}

fn token() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("canary{nanos:x}")
}

/// An XPath string literal for any text, including apostrophes.
fn lit(text: &str) -> String {
    if !text.contains('\'') {
        return format!("'{text}'");
    }
    let parts: Vec<String> = text.split('\'').map(|part| format!("'{part}'")).collect();
    format!("concat({})", parts.join(", \"'\", "))
}

/// One user's desktop: a home directory, a D-Bus session with an unlocked
/// throwaway keyring, and tauri-driver launching the app inside it.
struct Desktop {
    name: &'static str,
    home: tempfile::TempDir,
    driver: Child,
    port: u16,
    client: Mutex<Option<Client>>,
}

impl Desktop {
    fn start(name: &'static str) -> Desktop {
        let home = tempfile::tempdir().unwrap();
        let port = free_port();
        let native = free_port();
        let log = File::create(evidence_dir().join(format!("{name}-driver.log"))).unwrap();
        let script = r#"
            printf %s "$KEYRING_PASSWORD" | gnome-keyring-daemon --unlock --components=secrets >/dev/null
            printf %s "$DBUS_SESSION_BUS_ADDRESS" > "$HOME/.bus-address"
            exec tauri-driver --port "$DRIVER_PORT" --native-port "$NATIVE_PORT" \
                --native-driver /usr/bin/WebKitWebDriver
        "#;
        let driver = Command::new("dbus-run-session")
            .args(["--", "sh", "-c", script])
            .env("HOME", home.path())
            .env_remove("XDG_DATA_HOME")
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .env("KEYRING_PASSWORD", KEYRING_PASSWORD)
            .env("DRIVER_PORT", port.to_string())
            .env("NATIVE_PORT", native.to_string())
            .env("WEBKIT_DISABLE_DMABUF_RENDERER", "1")
            .stdin(Stdio::null())
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .process_group(0)
            .spawn()
            .expect("dbus-run-session must be installed");
        let desktop = Desktop {
            name,
            home,
            driver,
            port,
            client: Mutex::new(None),
        };
        let deadline = Instant::now() + WAIT;
        while TcpStream::connect(("127.0.0.1", port)).is_err()
            || !desktop.home.path().join(".bus-address").exists()
        {
            assert!(Instant::now() < deadline, "tauri-driver did not start");
            std::thread::sleep(Duration::from_millis(100));
        }
        desktop
    }

    /// Starts the app and waits for its main window to render.
    async fn launch(&self) -> R<Ui> {
        self.wait_for_exit()?;
        let mut capabilities = serde_json::Map::new();
        capabilities.insert(
            "tauri:options".into(),
            serde_json::json!({ "application": app_path() }),
        );
        let client = ClientBuilder::native()
            .capabilities(capabilities)
            .connect(&format!("http://127.0.0.1:{}", self.port))
            .await
            .map_err(err)?;
        *self.client.lock().unwrap() = Some(client.clone());
        let ui = Ui { client };
        ui.find("//a[@aria-label='Pigeon home']").await?;
        Ok(ui)
    }

    /// Quits through the app's own Quit Pigeon control and waits for the
    /// process to exit, as a user closing the app would.
    async fn quit(&self, ui: Ui) -> R {
        let quit = ui.find(&Ui::button_xpath("Quit Pigeon")).await?;
        // The session ends with the app, so these requests may fail.
        let _ = quit.click().await;
        let _ = ui.client.close().await;
        self.client.lock().unwrap().take();
        self.wait_for_exit()
    }

    fn wait_for_exit(&self) -> R {
        let deadline = Instant::now() + WAIT;
        while app_running() {
            if Instant::now() > deadline {
                return Err("the app did not exit".into());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        Ok(())
    }

    fn data_dir(&self) -> PathBuf {
        self.home.path().join(DATA_DIR)
    }

    /// Runs a command inside this desktop's D-Bus session.
    fn in_session(&self, program: &str, args: &[&str], stdin: Option<&str>) -> R<String> {
        let bus = std::fs::read_to_string(self.home.path().join(".bus-address")).map_err(err)?;
        let mut child = Command::new(program)
            .args(args)
            .env("HOME", self.home.path())
            .env("DBUS_SESSION_BUS_ADDRESS", bus)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(err)?;
        if let Some(input) = stdin {
            use std::io::Write;
            child
                .stdin
                .take()
                .unwrap()
                .write_all(input.as_bytes())
                .map_err(err)?;
        }
        drop(child.stdin.take());
        let output = child.wait_with_output().map_err(err)?;
        if !output.status.success() {
            return Err(format!(
                "{program} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            ));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    /// Saves a screenshot and the page text on failure, then fails the test.
    async fn finish(self, result: R) {
        let client = self.client.lock().unwrap().take();
        if let Err(error) = &result
            && let Some(client) = &client
        {
            let dir = evidence_dir();
            if let Ok(png) = client.screenshot().await {
                let _ = std::fs::write(dir.join(format!("{}-failure.png", self.name)), png);
            }
            if let Ok(text) = (Ui {
                client: client.clone(),
            })
            .page_text()
            .await
            {
                let _ = std::fs::write(
                    dir.join(format!("{}-failure.txt", self.name)),
                    format!("{error}\n\n{text}"),
                );
            }
        }
        if let Some(client) = client {
            let _ = client.close().await;
        }
        drop(self);
        if let Err(error) = result {
            panic!("{error}");
        }
    }
}

impl Drop for Desktop {
    fn drop(&mut self) {
        let group = format!("-{}", self.driver.id());
        let _ = Command::new("kill").args(["-TERM", "--", &group]).status();
        let _ = Command::new("pkill").args(["-f", &app_path()]).status();
        let _ = self.driver.wait();
    }
}

fn app_running() -> bool {
    Command::new("pgrep")
        .args(["-f", &app_path()])
        .stdout(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// The app's main window, located the way a user reads it: by visible text,
/// labels and accessible names.
struct Ui {
    client: Client,
}

impl Ui {
    async fn visible(&self, xpath: &str) -> R<Vec<Element>> {
        let mut shown = Vec::new();
        for element in self
            .client
            .find_all(Locator::XPath(xpath))
            .await
            .map_err(err)?
        {
            if element.is_displayed().await.unwrap_or(false) {
                shown.push(element);
            }
        }
        Ok(shown)
    }

    async fn find(&self, xpath: &str) -> R<Element> {
        let deadline = Instant::now() + WAIT;
        loop {
            if let Some(element) = self.visible(xpath).await?.into_iter().next() {
                return Ok(element);
            }
            if Instant::now() > deadline {
                return Err(format!("timed out waiting for {xpath}"));
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    async fn gone(&self, xpath: &str) -> R {
        let deadline = Instant::now() + WAIT;
        while !self.visible(xpath).await?.is_empty() {
            if Instant::now() > deadline {
                return Err(format!("still showing {xpath}"));
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        Ok(())
    }

    async fn click(&self, xpath: &str) -> R {
        let deadline = Instant::now() + WAIT;
        loop {
            let element = self.find(xpath).await?;
            // Dialogs scroll internally; bring the control into view first.
            let _ = self
                .client
                .execute(
                    "arguments[0].scrollIntoView({block: 'center'})",
                    vec![serde_json::to_value(&element).map_err(err)?],
                )
                .await;
            match element.click().await {
                Ok(()) => return Ok(()),
                // Re-rendered or briefly covered; find it again.
                Err(_) if Instant::now() < deadline => {
                    tokio::time::sleep(Duration::from_millis(200)).await
                }
                Err(error) => return Err(format!("clicking {xpath}: {error:?}")),
            }
        }
    }

    fn button_xpath(name: &str) -> String {
        format!(
            "//button[not(@disabled) and (normalize-space(.)={n} or @aria-label={n})]",
            n = lit(name)
        )
    }

    async fn click_button(&self, name: &str) -> R {
        self.click(&Self::button_xpath(name)).await
    }

    async fn click_link(&self, name: &str) -> R {
        self.click(&format!(
            "//a[normalize-space(.)={n} or @aria-label={n} or @title={n}]",
            n = lit(name)
        ))
        .await
    }

    /// The control a label names, through aria-label, label[for] or a
    /// wrapping label, optionally within `scope`.
    async fn field_in(&self, scope: &str, label: &str) -> R<Element> {
        let l = lit(label);
        self.find(&format!(
            "{scope}//*[(self::input or self::textarea or self::select or @role='textbox') and \
             (@aria-label={l} or @id=//label[normalize-space(.)={l}]/@for or \
             ancestor::label[starts-with(normalize-space(.), {l})])]"
        ))
        .await
    }

    async fn fill_in(&self, scope: &str, label: &str, text: &str) -> R {
        let field = self.field_in(scope, label).await?;
        field.send_keys(SELECT_ALL_AND_DELETE).await.map_err(err)?;
        // WebDriver types a line break as the Enter key.
        field
            .send_keys(&text.replace('\n', "\u{E007}"))
            .await
            .map_err(err)
    }

    async fn fill(&self, label: &str, text: &str) -> R {
        self.fill_in("", label, text).await
    }

    async fn value(&self, label: &str) -> R<String> {
        let field = self.field_in("", label).await?;
        match field.prop("value").await.map_err(err)? {
            Some(value) => Ok(value),
            None => field.text().await.map_err(err),
        }
    }

    async fn page_text(&self) -> R<String> {
        let value = self
            .client
            .execute("return document.body.innerText", vec![])
            .await
            .map_err(err)?;
        Ok(value.as_str().unwrap_or_default().to_owned())
    }

    async fn see(&self, text: &str) -> R {
        let deadline = Instant::now() + WAIT;
        while !self.page_text().await?.contains(text) {
            if Instant::now() > deadline {
                return Err(format!("timed out waiting to see {text:?}"));
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        Ok(())
    }

    async fn heading(&self, text: &str) -> R {
        self.find(&format!(
            "//*[self::h1 or self::h2][normalize-space(.)={}]",
            lit(text)
        ))
        .await
        .map(drop)
    }

    fn message_xpath(subject: &str) -> String {
        format!(
            "//button[starts-with(@aria-label, {})]",
            lit(&format!("{subject} — "))
        )
    }

    async fn search(&self, query: &str) -> R {
        self.fill("Search mail", query).await
    }

    async fn scroll_to(&self, element: &Element) -> R {
        self.client
            .execute(
                "arguments[0].scrollIntoView({block: 'center'})",
                vec![serde_json::to_value(element).map_err(err)?],
            )
            .await
            .map(drop)
            .map_err(err)
    }

    async fn screenshot(&self, name: &str) -> R {
        let png = self.client.screenshot().await.map_err(err)?;
        std::fs::write(evidence_dir().join(format!("{name}.png")), png).map_err(err)
    }
}

/// Fills the Connect an account dialog. `port` is the IMAP port (993, or a
/// relay in front of it); `trust_test_ca` adds the disposable server's CA.
async fn fill_account(ui: &Ui, port: u16, trust_test_ca: bool, password: &str) -> R {
    let dialog = "//dialog[@open]";
    if ui.visible(dialog).await?.is_empty() {
        ui.click_button("Connect an account").await?;
        ui.fill_in(dialog, "Account name", "Native").await?;
        ui.fill_in(dialog, "Email address", ADDRESS).await?;
        ui.fill_in(dialog, "IMAP server", "localhost").await?;
        ui.click("//summary[normalize-space(.)='Connection settings']")
            .await?;
        ui.fill_in(dialog, "Port", &port.to_string()).await?;
    }
    if trust_test_ca {
        let pem = std::fs::read_to_string("/pki/ca.pem").map_err(err)?;
        ui.fill_in(dialog, "Additional CA certificate", pem.trim())
            .await?;
    }
    // Submit from the keyboard, as the form allows.
    ui.fill_in(dialog, "Password or app password", &format!("{password}\n"))
        .await
}

async fn connect(ui: &Ui, port: u16) -> R {
    fill_account(ui, port, true, PASSWORD).await?;
    ui.gone("//dialog[@open]").await?;
    ui.click_link("Open Native inbox").await?;
    ui.find(&Ui::message_xpath("Invoice 4471")).await.map(drop)
}

fn alert_with(text: &str) -> String {
    format!("//*[@role='alert'][contains(., {})]", lit(text))
}

#[tokio::test]
#[ignore = "needs the desktop and mail server from tools/native-e2e/run.sh"]
async fn an_account_connects_only_with_a_trusted_certificate_and_password_then_reads_and_searches()
{
    let desktop = Desktop::start("connect-read-search");
    let result = async {
        let ui = desktop.launch().await?;
        ui.heading("Your inbox starts here.").await?;

        // The server's certificate is not trusted until its CA is added.
        fill_account(&ui, 993, false, PASSWORD).await?;
        ui.find(&alert_with("verified TLS connection")).await?;
        // A wrong password is refused, and the field is cleared.
        fill_account(&ui, 993, true, "not-the-password").await?;
        let rejected = ui.find(&alert_with("rejected your sign-in")).await?;
        if !ui.value("Password or app password").await?.is_empty() {
            return Err("the rejected password stayed in the form".into());
        }
        ui.scroll_to(&rejected).await?;
        ui.screenshot("connect-rejected-password").await?;

        fill_account(&ui, 993, true, PASSWORD).await?;
        ui.gone("//dialog[@open]").await?;
        ui.click_link("Open Native inbox").await?;
        ui.click(&Ui::message_xpath("Invoice 4471")).await?;
        ui.heading("Invoice 4471").await?;
        ui.see("Please find the cafe receipt").await?;
        ui.screenshot("connect-read-message").await?;

        // Search across folders: Junk stays out unless asked for.
        ui.click_link("All mail").await?;
        ui.search("invoice").await?;
        ui.find(&Ui::message_xpath("Invoice 4471")).await?;
        ui.gone(&Ui::message_xpath("Unwanted invoice")).await?;
        ui.search("folder:Archive migration").await?;
        ui.find(&Ui::message_xpath("Project notes")).await?;
        ui.gone(&Ui::message_xpath("Invoice 4471")).await?;
        ui.search("is:banana").await?;
        ui.heading("Search could not finish").await?;
        ui.search("nobody matches this").await?;
        ui.heading("No matching mail").await?;
        ui.screenshot("search-empty").await?;

        // Mail is encrypted at rest and the password is never written to disk.
        let mut found_db = false;
        for name in ["mail.db", "mail.db-wal"] {
            let Ok(bytes) = std::fs::read(desktop.data_dir().join(name)) else {
                continue;
            };
            found_db |= name == "mail.db";
            if contains(&bytes, b"cafe receipt") || contains(&bytes, b"SQLite format 3\0") {
                return Err(format!("{name} holds readable mail"));
            }
        }
        if !found_db {
            return Err(format!("no store at {}", desktop.data_dir().display()));
        }
        if let Some(path) = file_containing(desktop.home.path(), PASSWORD.as_bytes()) {
            return Err(format!(
                "the account password is on disk in {}",
                path.display()
            ));
        }
        Ok(())
    }
    .await;
    desktop.finish(result).await;
}

#[tokio::test]
#[ignore = "needs the desktop and mail server from tools/native-e2e/run.sh"]
async fn sent_mail_is_delivered_once_and_saved_to_sent_and_failures_are_explained() {
    let desktop = Desktop::start("send");
    let result = async {
        let ui = desktop.launch().await?;
        connect(&ui, 993).await?;
        ui.click_link("Settings").await?;
        ui.click("//*[@role='group' and @aria-label='Undo send']//button[normalize-space(.)='Off']")
            .await?;
        ui.find("//*[@role='group' and @aria-label='Undo send']//button[normalize-space(.)='Off' and @aria-pressed='true']")
            .await?;

        // Accepted: delivered exactly once and saved to Sent.
        let sent = token();
        compose(&ui, "Friend <friend@pigeon.test>", &format!("Native {sent}"), &format!("Body {sent}")).await?;
        eventually("one delivery", || Ok(spooled(&sent) == 1)).await?;
        eventually("a copy in Sent", || Ok(in_folder("Sent", &sent)? == 1)).await?;
        // Delivered mail leaves the Outbox.
        ui.gone(&outbox_item(&sent)).await?;
        ui.see("Nothing waiting to send.").await?;
        ui.screenshot("send-accepted").await?;

        // Refused by the server: explained, never delivered, and editable.
        let refused = token();
        compose(&ui, "reject-rcpt@pigeon.test", &format!("Refused {refused}"), &format!("Body {refused}")).await?;
        let item = outbox_item(&refused);
        ui.find(&format!("{item}[contains(., 'Not sent:')]")).await?;
        ui.screenshot("send-refused").await?;
        if spooled(&refused) != 0 {
            return Err("a refused message was delivered".into());
        }
        ui.click(&format!("{item}//button[normalize-space(.)='Edit']")).await?;
        ui.find("//form[@aria-label='New message']").await?;
        let subject = ui.value("Subject").await?;
        if subject != format!("Refused {refused}") {
            return Err(format!("editing reopened {subject:?}"));
        }
        if !ui.value("Message").await?.contains(&refused) {
            return Err("editing lost the message text".into());
        }

        // Unknown outcome: the server took the message but never answered.
        let unknown = token();
        compose(&ui, "drop-after-data@pigeon.test", &format!("Unknown {unknown}"), "Body").await?;
        let item = outbox_item(&unknown);
        ui.find(&format!("{item}[contains(., 'can’t tell whether this was sent')]"))
            .await?;
        ui.screenshot("send-unknown").await?;
        eventually("the one copy the server kept", || Ok(spooled(&unknown) == 1)).await?;
        tokio::time::sleep(Duration::from_secs(5)).await;
        if spooled(&unknown) != 1 {
            return Err("an unknown outcome was sent again without asking".into());
        }
        ui.click(&format!("{item}//button[normalize-space(.)='It was sent']"))
            .await?;
        ui.gone(&item).await
    }
    .await;
    desktop.finish(result).await;
}

#[tokio::test]
#[ignore = "needs the desktop and mail server from tools/native-e2e/run.sh"]
async fn cached_mail_searches_and_drafts_survive_a_restart_offline_and_sync_recovers() {
    let desktop = Desktop::start("restart-offline");
    let offline = Arc::new(AtomicBool::new(false));
    let port = relay(993, offline.clone());
    let draft = token();
    let result = async {
        let ui = desktop.launch().await?;
        connect(&ui, port).await?;
        ui.search("receipt").await?;
        ui.click_button("Save search").await?;
        ui.fill_in("//dialog[@open]", "Search name", "Receipts")
            .await?;
        ui.click("//dialog[@open]//button[normalize-space(.)='Save']")
            .await?;
        ui.find("//a[normalize-space(.)='Receipts']").await?;
        ui.click_link("New message").await?;
        ui.fill("Subject", &format!("Draft {draft}")).await?;
        ui.fill("Message", "Kept on this device").await?;
        ui.find("//form[@aria-label='New message']//*[@role='status'][normalize-space(.)='Draft saved on this device']")
            .await?;
        desktop.quit(ui).await?;

        // Reopen with the mail server unreachable.
        offline.store(true, Ordering::SeqCst);
        let ui = desktop.launch().await?;
        ui.click_link("All inboxes").await?;
        ui.click(&Ui::message_xpath("Invoice 4471")).await?;
        ui.see("Please find the cafe receipt").await?;
        ui.find("//a[normalize-space(.)='Receipts']").await?;
        ui.click_button("Refresh mail").await?;
        ui.see("Sync needs attention").await?;
        ui.screenshot("offline-after-restart").await?;
        ui.click_link("Drafts").await?;
        ui.see(&format!("Draft {draft}")).await?;

        // The server comes back and a refresh clears the problem.
        offline.store(false, Ordering::SeqCst);
        ui.click_link("All inboxes").await?;
        ui.click_button("Refresh mail").await?;
        let deadline = Instant::now() + WAIT;
        while ui.page_text().await?.contains("Sync needs attention") {
            if Instant::now() > deadline {
                return Err("sync did not recover once the server was back".into());
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        Ok(())
    }
    .await;
    desktop.finish(result).await;
}

#[tokio::test]
#[ignore = "needs the desktop and mail server from tools/native-e2e/run.sh"]
async fn a_locked_keyring_hides_mail_until_it_is_unlocked() {
    let desktop = Desktop::start("locked-keyring");
    let result = async {
        let ui = desktop.launch().await?;
        connect(&ui, 993).await?;
        desktop.quit(ui).await?;

        desktop.in_session(
            "gdbus",
            &[
                "call",
                "--session",
                "--dest",
                "org.freedesktop.secrets",
                "--object-path",
                "/org/freedesktop/secrets",
                "--method",
                "org.freedesktop.Secret.Service.Lock",
                "['/org/freedesktop/secrets/aliases/default']",
            ],
            None,
        )?;
        let ui = desktop.launch().await?;
        ui.heading("Your mail store is unavailable").await?;
        if ui.page_text().await?.contains("Invoice 4471") {
            return Err("mail was shown while the keyring was locked".into());
        }
        ui.screenshot("keyring-locked").await?;

        // The user unlocks their keyring, then asks Pigeon to try again.
        desktop.in_session(
            "gnome-keyring-daemon",
            &["--replace", "--unlock", "--components=secrets"],
            Some(KEYRING_PASSWORD),
        )?;
        ui.click_button("Unlock store").await?;
        ui.click_link("All inboxes").await?;
        ui.find(&Ui::message_xpath("Invoice 4471")).await.map(drop)
    }
    .await;
    desktop.finish(result).await;
}

async fn compose(ui: &Ui, to: &str, subject: &str, body: &str) -> R {
    ui.click_link("New message").await?;
    let form = "//form[@aria-label='New message']";
    ui.fill_in(form, "To", to).await?;
    ui.fill_in(form, "Subject", subject).await?;
    ui.fill_in(form, "Message", body).await?;
    ui.click(&format!("{form}//button[normalize-space(.)='Send']"))
        .await?;
    ui.heading("Outbox").await
}

fn outbox_item(token: &str) -> String {
    format!("//ul[@aria-label='Outbox']/li[contains(., {})]", lit(token))
}

async fn eventually(what: &str, mut check: impl FnMut() -> R<bool>) -> R {
    let deadline = Instant::now() + WAIT;
    while !check()? {
        if Instant::now() > deadline {
            return Err(format!("timed out waiting for {what}"));
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    Ok(())
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

fn file_containing(dir: &Path, needle: &[u8]) -> Option<PathBuf> {
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let path = entry.path();
        let kind = entry.file_type().ok()?;
        if kind.is_dir() {
            if let Some(found) = file_containing(&path, needle) {
                return Some(found);
            }
        } else if kind.is_file() {
            let mut bytes = Vec::new();
            if File::open(&path)
                .and_then(|mut file| file.read_to_end(&mut bytes))
                .is_ok()
                && contains(&bytes, needle)
            {
                return Some(path);
            }
        }
    }
    None
}

/// Messages the SMTP server spooled that contain `token`.
fn spooled(token: &str) -> usize {
    std::fs::read_dir("/pki/smtp-spool")
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "eml"))
                .filter(|entry| {
                    std::fs::read_to_string(entry.path()).is_ok_and(|text| text.contains(token))
                })
                .count()
        })
        .unwrap_or(0)
}

/// Messages in a server folder whose subject contains `token`, seen by a
/// second IMAP client.
fn in_folder(folder: &str, token: &str) -> R<usize> {
    let mut tls = native_tls::TlsConnector::builder();
    let pem = std::fs::read("/pki/ca.pem").map_err(err)?;
    tls.add_root_certificate(native_tls::Certificate::from_pem(&pem).map_err(err)?);
    let mut session = imap::connect(("localhost", 993), "localhost", &tls.build().map_err(err)?)
        .map_err(err)?
        .login(ADDRESS, PASSWORD)
        .map_err(|(error, _)| err(error))?;
    session.examine(folder).map_err(err)?;
    let found = session
        .search(format!("SUBJECT \"{token}\""))
        .map_err(err)?
        .len();
    let _ = session.logout();
    Ok(found)
}

/// A TCP relay to the IMAP server that refuses new connections while
/// `offline` is set, standing in for a network outage.
fn relay(target: u16, offline: Arc<AtomicBool>) -> u16 {
    let port = free_port();
    std::thread::spawn(move || {
        let mut listener: Option<TcpListener> = None;
        loop {
            if offline.load(Ordering::SeqCst) {
                listener = None;
            } else if listener.is_none() {
                let bound = TcpListener::bind(("127.0.0.1", port)).unwrap();
                bound.set_nonblocking(true).unwrap();
                listener = Some(bound);
            }
            let Some((client, _)) = listener.as_ref().and_then(|l| l.accept().ok()) else {
                std::thread::sleep(Duration::from_millis(10));
                continue;
            };
            client.set_nonblocking(false).unwrap();
            let Ok(server) = TcpStream::connect(("127.0.0.1", target)) else {
                continue;
            };
            for (mut from, mut to) in [
                (client.try_clone().unwrap(), server.try_clone().unwrap()),
                (server, client),
            ] {
                std::thread::spawn(move || {
                    let _ = std::io::copy(&mut from, &mut to);
                    let _ = to.shutdown(std::net::Shutdown::Both);
                });
            }
        }
    });
    while TcpStream::connect(("127.0.0.1", port)).is_err() {
        std::thread::sleep(Duration::from_millis(10));
    }
    port
}
