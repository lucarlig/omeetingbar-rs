//! Access to the user's Google account, in one of two ways.
//!
//! * The program's own login (`omeetingbar login`): the default browser asks for
//!   consent and hands the answer to a port on this machine, as Google wants it
//!   for desktop apps (RFC 8252, with PKCE). Nothing keeps running.
//! * Without one, the account in GNOME Online Accounts, over D-Bus. Its helper is
//!   ended again if it was this program that started it.

use std::collections::HashMap;
use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{self, Command, Stdio};
use std::thread;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::Utc;
use rustix::process::{Pid, Signal, kill_process};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use ureq::Agent;
use zbus::{OwnedObjectPath, OwnedVariant};

use crate::{cache, config, http, msg};

const AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const REVOKE_URL: &str = "https://oauth2.googleapis.com/revoke";
/// Read only: the list of calendars, and their events.
const SCOPES: &str = "https://www.googleapis.com/auth/calendar.calendarlist.readonly \
                      https://www.googleapis.com/auth/calendar.events.readonly";

pub const LOGIN_COMMAND: &str = "omeetingbar login";
pub const GOA_DIALOG: &str = "gnome-online-accounts-gtk";

#[derive(Debug)]
pub enum LoginError {
    NoAccount,
    /// Google or GNOME Online Accounts wants the user to sign in again.
    SignIn,
    Failed(String),
}

pub fn has_own() -> bool {
    path().exists()
}

/// Where to sign in again.
pub fn place() -> &'static str {
    if has_own() { LOGIN_COMMAND } else { GOA_DIALOG }
}

/// One access token, or the reason there is none, for every account.
pub fn tokens(agent: &Agent) -> Result<Vec<Result<String, LoginError>>, LoginError> {
    if has_own() {
        return Ok(vec![own_token(agent)]);
    }
    goa_passes().map_err(|error| match goa_error(error) {
        LoginError::Failed(_) => LoginError::Failed(msg!("goaDown", GOA_DIALOG)),
        error => error,
    })
}

/// Whether the next tokens are ones kept from an earlier run.
pub fn has_kept() -> bool {
    !has_own() && kept(&cache::load(&pass_file()), accounts_changed_at(), Utc::now().timestamp()).is_some()
}

/// Google refused a kept token: the next run gets a new one.
pub fn forget_kept() {
    let _ = fs::remove_file(pass_file());
}

// --- GNOME Online Accounts --------------------------------------------------

//
// Its helper takes some 25 MB and never ends by itself, but what it hands out is
// good for up to an hour. So that is kept, and the helper runs only to renew it.

const GOA: &str = "org.gnome.OnlineAccounts";
/// Started by the helper, for accounts of another kind.
const GOA_IDENTITY: &str = "org.gnome.Identity";
const GOA_ACCOUNT: &str = "org.gnome.OnlineAccounts.Account";
const GOA_OAUTH2: &str = "org.gnome.OnlineAccounts.OAuth2Based";

const PASS_FILE: &str = "goa.json";
/// A token is not used up to its last second: a check takes a while.
const MARGIN_SECONDS: i64 = 120;
const LONGEST_SECONDS: i64 = 3600;

type Interfaces = HashMap<String, HashMap<String, OwnedVariant>>;

fn goa_error(error: zbus::Error) -> LoginError {
    match &error {
        zbus::Error::MethodError(name, ..) if name.as_str().ends_with(".NotAuthorized") => LoginError::SignIn,
        zbus::Error::MethodError(name, ..) => {
            LoginError::Failed(name.as_str().rsplit('.').next().unwrap_or_default().to_string())
        }
        _ => LoginError::Failed("D-Bus".into()),
    }
}

fn pass_file() -> PathBuf {
    cache::runtime_dir().join(PASS_FILE)
}

/// Changes with every account that is added, removed or switched off in GNOME.
fn accounts_changed_at() -> i64 {
    let config = env::var_os("XDG_CONFIG_HOME").filter(|dir| !dir.is_empty()).map(PathBuf::from);
    let file = config.unwrap_or_else(|| config::home().join(".config")).join("goa-1.0/accounts.conf");
    fs::metadata(file).map_or(0, |info| info.mtime() * 1000 + info.mtime_nsec() / 1_000_000)
}

/// The tokens of an earlier run, while they are good.
fn kept(saved: &Value, accounts: i64, now: i64) -> Option<Vec<String>> {
    let left = saved["until"].as_i64()? - now;
    // More than Google ever gives means the clock went back since.
    let is_good = saved["accounts"] == accounts && (1..=LONGEST_SECONDS).contains(&left);
    let tokens = saved["tokens"].as_array().filter(|_| is_good)?;
    tokens.iter().map(|token| token.as_str().map(str::to_string)).collect()
}

fn goa_passes() -> zbus::Result<Vec<Result<String, LoginError>>> {
    let file = pass_file();
    // The bar and the clock can ask at the same time: the second one waits here,
    // and then finds the tokens of the first.
    let _lock = cache::lock(&file.with_extension("lock"));
    let (accounts, now) = (accounts_changed_at(), Utc::now().timestamp());
    let saved = cache::load(&file);
    if let Some(tokens) = kept(&saved, accounts, now) {
        return Ok(tokens.into_iter().map(Ok).collect());
    }
    let Answer { passes, at, helpers } = zbus::block_on(with_helper(&file, &saved))?;
    let until = passes.iter().map(|pass| pass.as_ref().map_or(0, |(_, left)| i64::from(*left))).min();
    let tokens: Vec<Result<String, LoginError>> =
        passes.into_iter().map(|pass| pass.map(|(token, _)| token)).collect();
    let good: Vec<&String> = tokens.iter().filter_map(|token| token.as_ref().ok()).collect();
    match until {
        // Without the copy, the next run asks the helper again.
        Some(left) if good.len() == tokens.len() && left > MARGIN_SECONDS => {
            let until = at + left.min(LONGEST_SECONDS) - MARGIN_SECONDS;
            let _ = cache::write(
                &file,
                &json!({"accounts": accounts, "until": until, "tokens": good, "helpers": helpers}),
            );
        }
        _ => {
            let _ = cache::write(&file, &json!({"helpers": helpers}));
        }
    }
    Ok(tokens)
}

type Pass = Result<(String, i32), LoginError>;

struct Answer {
    passes: Vec<Pass>,
    at: i64,
    /// The processes that were told to end.
    helpers: Vec<u32>,
}

/// Asks the helper, and ends it if nobody had it running before.
async fn with_helper(file: &Path, saved: &Value) -> zbus::Result<Answer> {
    let bus = zbus::connection::Builder::session().method_timeout(Duration::from_secs(10)).build().await?;
    // One from a run that was cut short is this program's as well.
    let left_over = |pid: u32| saved["helpers"].as_array().is_some_and(|pids| pids.contains(&json!(pid)));
    let is_ours = async |name| owner(&bus, name).await.is_none_or(left_over);
    let mut ours = Vec::new();
    if is_ours(GOA).await {
        // This order: the second process asks the first at its start, which would
        // bring it back.
        ours = if is_ours(GOA_IDENTITY).await { vec![GOA_IDENTITY, GOA] } else { vec![GOA] };
        call_bus::<u32>(&bus, "StartServiceByName", &(GOA, 0_u32)).await?;
        // The helper does not wait for its second process, which can take longer
        // to start than the answers below.
        let _ = call_bus::<u32>(&bus, "StartServiceByName", &(GOA_IDENTITY, 0_u32)).await;
    }
    let helpers = owners(&bus, &ours).await;
    let _ = cache::write(file, &json!({"helpers": helpers}));
    let passes = goa_tokens(&bus).await;
    let now = Utc::now().timestamp();
    for pid in &helpers {
        if let Some(pid) = i32::try_from(*pid).ok().and_then(Pid::from_raw) {
            let _ = kill_process(pid, Signal::TERM);
        }
    }
    Ok(Answer { passes: passes?, at: now, helpers })
}

async fn call_bus<T>(
    bus: &zbus::Connection,
    method: &str,
    arguments: &(impl serde::Serialize + zbus::zvariant::DynamicType),
) -> zbus::Result<T>
where
    T: serde::de::DeserializeOwned + zbus::zvariant::Type,
{
    const BUS: &str = "org.freedesktop.DBus";
    bus.call_method(Some(BUS), "/org/freedesktop/DBus", Some(BUS), method, arguments)
        .await?
        .body()
        .deserialize()
}

/// The process behind a name on the bus.
async fn owner(bus: &zbus::Connection, name: &str) -> Option<u32> {
    call_bus(bus, "GetConnectionUnixProcessID", &(name,)).await.ok()
}

async fn owners(bus: &zbus::Connection, names: &[&str]) -> Vec<u32> {
    let mut pids = Vec::new();
    for name in names {
        pids.extend(owner(bus, name).await);
    }
    pids
}

async fn goa_tokens(bus: &zbus::Connection) -> zbus::Result<Vec<Pass>> {
    let answer = bus
        .call_method(
            Some(GOA),
            "/org/gnome/OnlineAccounts",
            Some("org.freedesktop.DBus.ObjectManager"),
            "GetManagedObjects",
            &(),
        )
        .await?;
    let objects: HashMap<OwnedObjectPath, Interfaces> = answer.body().deserialize()?;
    let mut paths: Vec<&OwnedObjectPath> = objects
        .iter()
        .filter(|(_, interfaces)| is_google_calendar(interfaces))
        .map(|(path, _)| path)
        .collect();
    paths.sort_by_key(|path| path.as_str());
    let mut tokens = Vec::new();
    for path in paths {
        tokens.push(goa_token(bus, path).await.map_err(goa_error));
    }
    Ok(tokens)
}

fn is_google_calendar(interfaces: &Interfaces) -> bool {
    let Some(account) = interfaces.get(GOA_ACCOUNT) else { return false };
    let is_google = account
        .get("ProviderType")
        .and_then(|value| <&str>::try_from(value).ok())
        .is_some_and(|provider| provider == "google");
    let is_off =
        account.get("CalendarDisabled").and_then(|value| bool::try_from(value).ok()).unwrap_or(false);
    is_google && !is_off && interfaces.contains_key(GOA_OAUTH2)
}

async fn goa_token(bus: &zbus::Connection, path: &OwnedObjectPath) -> zbus::Result<(String, i32)> {
    // Renews the token when it is about to run out.
    bus.call_method(Some(GOA), path, Some(GOA_ACCOUNT), "EnsureCredentials", &()).await?;
    let answer = bus.call_method(Some(GOA), path, Some(GOA_OAUTH2), "GetAccessToken", &()).await?;
    answer.body().deserialize()
}

// --- the program's own login ------------------------------------------------

fn path() -> PathBuf {
    let state = env::var_os("XDG_STATE_HOME").filter(|dir| !dir.is_empty()).map(PathBuf::from);
    state.unwrap_or_else(|| config::home().join(".local/state")).join("omeetingbar/google.json")
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

fn own_token(agent: &Agent) -> Result<String, LoginError> {
    let saved = cache::load(&path());
    let form = [
        ("grant_type", "refresh_token"),
        ("client_id", text(&saved, "client_id")),
        ("client_secret", text(&saved, "client_secret")),
        ("refresh_token", text(&saved, "refresh_token")),
    ];
    match http::post_form(agent, TOKEN_URL, &form) {
        Ok((200, answer)) if !text(&answer, "access_token").is_empty() => {
            Ok(text(&answer, "access_token").to_string())
        }
        Ok((400 | 401, _)) => Err(LoginError::SignIn),
        Ok((status, _)) => Err(LoginError::Failed(format!("HTTP {status}"))),
        Err(failure) => Err(LoginError::Failed(failure.describe())),
    }
}

/// The client that a Google Cloud project gives out for desktop apps, from the
/// file the console offers for download, or from the last login.
fn client(file: Option<&Path>) -> Result<(String, String), String> {
    let stored = match file {
        Some(file) => {
            let json = cache::load(file);
            json.get("installed")
                .cloned()
                .ok_or_else(|| format!("{} is no OAuth client of the type \"Desktop app\"", file.display()))?
        }
        None => cache::load(&path()),
    };
    let id = text(&stored, "client_id");
    if id.is_empty() {
        return Err("No OAuth client yet. Pass the file from the Google Cloud console: \
                    omeetingbar login --client FILE (see README.md)"
            .into());
    }
    Ok((id.to_string(), text(&stored, "client_secret").to_string()))
}

fn random() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    let read = fs::File::open("/dev/urandom").and_then(|mut file| file.read_exact(&mut bytes));
    read.map_err(|error| format!("/dev/urandom: {error}"))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

pub fn encode(text: &str) -> String {
    let keep = |byte: u8| byte.is_ascii_alphanumeric() || b"-._~".contains(&byte);
    text.bytes()
        .map(|byte| if keep(byte) { char::from(byte).to_string() } else { format!("%{byte:02X}") })
        .collect()
}

fn decode(text: &str) -> String {
    let mut bytes = Vec::new();
    let mut rest = text.as_bytes();
    while let [first, tail @ ..] = rest {
        let hex = tail.get(..2).and_then(|hex| std::str::from_utf8(hex).ok());
        match (first, hex.and_then(|hex| u8::from_str_radix(hex, 16).ok())) {
            (b'%', Some(byte)) => {
                bytes.push(byte);
                rest = &tail[2..];
            }
            (first, _) => {
                bytes.push(if *first == b'+' { b' ' } else { *first });
                rest = tail;
            }
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

pub fn login(client_file: Option<&Path>) -> Result<(), String> {
    let (id, secret) = client(client_file)?;
    let (verifier, state) = (random()?, random()?);
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|error| error.to_string())?;
    let port = listener.local_addr().map_err(|error| error.to_string())?.port();
    let redirect = format!("http://127.0.0.1:{port}");
    let query = [
        ("client_id", id.as_str()),
        ("redirect_uri", &redirect),
        ("response_type", "code"),
        ("scope", SCOPES),
        ("code_challenge", &challenge),
        ("code_challenge_method", "S256"),
        ("state", &state),
        ("access_type", "offline"),
        // Google sends a refresh token only along with the consent page.
        ("prompt", "consent"),
    ]
    .map(|(key, value)| format!("{key}={}", encode(value)))
    .join("&");
    let url = format!("{AUTH_URL}?{query}");
    println!("Sign in with Google in your browser. If no page opens, open this one:\n\n{url}\n");
    let _ = Command::new("xdg-open").arg(&url).stdout(Stdio::null()).stderr(Stdio::null()).spawn();

    thread::spawn(|| {
        thread::sleep(Duration::from_secs(300));
        eprintln!("omeetingbar: no answer from the browser within 5 minutes");
        process::exit(1);
    });
    let code = listener
        .incoming()
        .flatten()
        .find_map(|stream| browser_answer(&stream, &state))
        .ok_or("the browser's answer could not be read")??;

    let form = [
        ("grant_type", "authorization_code"),
        ("client_id", &id),
        ("client_secret", &secret),
        ("code", &code),
        ("code_verifier", &verifier),
        ("redirect_uri", &redirect),
    ];
    let (status, answer) =
        http::post_form(&http::agent(), TOKEN_URL, &form).map_err(|failure| failure.describe())?;
    let token = text(&answer, "refresh_token");
    if token.is_empty() {
        return Err(format!("Google gave no login (HTTP {status} {})", text(&answer, "error")));
    }
    let saved = json!({"client_id": id, "client_secret": secret, "refresh_token": token});
    cache::write(&path(), &saved).map_err(|error| format!("{}: {error}", path().display()))?;
    forget_calendars();
    println!("Signed in.");
    refresh_bar();
    Ok(())
}

/// Tells the running bar, if there is one.
fn refresh_bar() {
    let _ = Command::new("omarchy-shell")
        .args(["omeetingbar", "refresh"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// The code from the browser's request; None for any other request, such as one
/// for an icon.
fn browser_answer(mut stream: &TcpStream, state: &str) -> Option<Result<String, String>> {
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    let mut line = String::new();
    BufReader::new(stream.take(8192)).read_line(&mut line).ok()?;
    let answer = parse_answer(&line, state);
    let (status, text) = match &answer {
        Some(Ok(_)) => ("200 OK", "Signed in. You can close this tab."),
        Some(Err(_)) => ("200 OK", "Google did not sign you in. You can close this tab."),
        None => ("404 Not Found", "Not found."),
    };
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n{text}",
        text.len()
    );
    answer
}

fn parse_answer(request_line: &str, state: &str) -> Option<Result<String, String>> {
    let target = request_line.strip_prefix("GET ")?.split(' ').next()?;
    let query: HashMap<&str, String> = target
        .split_once('?')?
        .1
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .map(|(key, value)| (key, decode(value)))
        .collect();
    // Without the state of this login, the request is not Google's answer to it.
    if query.get("state").map(String::as_str) != Some(state) {
        return None;
    }
    match (query.get("code"), query.get("error")) {
        (Some(code), None) => Some(Ok(code.clone())),
        (_, Some(error)) => Some(Err(format!("Google answered: {error}"))),
        _ => None,
    }
}

pub fn logout() -> Result<(), String> {
    if !has_own() {
        println!("There is no login to remove.");
        return Ok(());
    }
    let saved = cache::load(&path());
    let revoked = http::post_form(&http::agent(), REVOKE_URL, &[("token", text(&saved, "refresh_token"))]);
    fs::remove_file(path()).map_err(|error| format!("{}: {error}", path().display()))?;
    forget_calendars();
    match revoked {
        Ok((200, _)) => println!("Signed out."),
        _ => println!(
            "Signed out here, but Google could not be told. Remove the access yourself: \
             https://myaccount.google.com/connections"
        ),
    }
    Ok(())
}

/// The calendars of the login before must not be shown under the next one.
fn forget_calendars() {
    for copy in [crate::google::STATE_FILE, crate::agenda::COPY_FILE, PASS_FILE] {
        let _ = fs::remove_file(cache::runtime_dir().join(copy));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_answer_to_this_login_counts() {
        let answer = |line: &str| parse_answer(line, "s1");
        assert_eq!(answer("GET /?state=s1&code=4%2Fab-c HTTP/1.1"), Some(Ok("4/ab-c".into())));
        assert_eq!(answer("GET /?state=other&code=x HTTP/1.1"), None);
        assert_eq!(answer("GET /?code=x HTTP/1.1"), None);
        assert_eq!(answer("GET /favicon.ico HTTP/1.1"), None);
        assert_eq!(answer("POST /?state=s1&code=x HTTP/1.1"), None);
        assert_eq!(answer(""), None);
        let refused = answer("GET /?error=access_denied&state=s1 HTTP/1.1");
        assert_eq!(refused, Some(Err("Google answered: access_denied".into())));
    }

    #[test]
    fn tokens_are_kept_while_they_are_good() {
        let saved = json!({"accounts": 7, "until": 5000, "tokens": ["a", "b"]});
        assert_eq!(kept(&saved, 7, 4000), Some(vec!["a".to_string(), "b".to_string()]));
        assert_eq!(kept(&saved, 7, 5000), None, "run out");
        assert_eq!(kept(&saved, 7, 1000), None, "the clock went back");
        assert_eq!(kept(&saved, 8, 4000), None, "the accounts changed");
        assert_eq!(kept(&json!({"helpers": [1]}), 7, 4000), None, "a run that was cut short");
        assert_eq!(kept(&json!({}), 0, 0), None);
    }

    #[test]
    fn urls_are_encoded_and_decoded() {
        assert_eq!(encode("a b#c@d/ü"), "a%20b%23c%40d%2F%C3%BC");
        assert_eq!(decode("a%20b%23c+d%2F%C3%BC%"), "a b#c d/ü%");
    }

    #[test]
    fn the_challenge_is_the_one_of_rfc_7636() {
        let digest = Sha256::digest(b"dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk");
        assert_eq!(URL_SAFE_NO_PAD.encode(digest), "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
    }
}
