use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use aes::Aes128;
use base64::{Engine, engine::general_purpose::URL_SAFE};
use cbc::cipher::{BlockModeEncrypt, KeyIvInit, block_padding::Pkcs7};
use getrandom::SysRng;
use hmac::{Hmac, KeyInit, Mac};
use recorders_core::{RecorderError, Result};
use recorders_plaud::{
    PlaudAccount,
    testing::{Http, Request, Response, restore_with, sign_in_with},
};
use rsa::{
    PrivateKey,
    pkcs8::{EncodePrivateKey, EncodePublicKey, LineEnding},
};
use serde_json::{Value, json};
use sha2::Sha256;

/// An answer that replaces the usual one.
#[derive(Clone, Debug)]
pub enum Reply {
    /// An HTTP status without content.
    Http(u16),
    /// Any content, with HTTP status 200.
    Text(String),
    /// The network fails.
    Unreachable,
}

/// A request that the service received.
struct Seen {
    line: String,
    headers: Vec<(&'static str, String)>,
    body: String,
}

struct State {
    account: String,
    key: PrivateKey,
    is_bound: bool,
    newest: (String, u32),
    replies: Vec<(&'static str, Reply)>,
    seen: Vec<Seen>,
}

/// A simulated Plaud account service with one user.
pub struct Cloud {
    response_key: [u8; 32],
    state: Mutex<State>,
}

/// One of two 2048-bit keys. They are slow to make, so the process shares them.
pub fn key_pair(index: usize) -> PrivateKey {
    static KEYS: [OnceLock<PrivateKey>; 2] = [OnceLock::new(), OnceLock::new()];
    #[expect(clippy::expect_used, reason = "a simulator cannot go on without keys")]
    let make = || PrivateKey::new(&mut SysRng, 2048).expect("the system has random numbers");
    KEYS[index].get_or_init(make).clone()
}

impl Cloud {
    /// The email address and the password that it accepts.
    pub const LOGIN: (&str, &str) = ("owner@example.com", "a pass&word");

    /// Starts a service whose user owns the default [`NotePro`](crate::NotePro).
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            response_key: crate::random(),
            state: Mutex::new(State {
                account: "simulated-account".into(),
                key: key_pair(0),
                is_bound: true,
                newest: ("V67585".into(), 67_585),
                replies: Vec::new(),
                seen: Vec::new(),
            }),
        })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The key that opens its encrypted replies, as an application supplies it.
    pub fn response_key(&self) -> String {
        URL_SAFE.encode(self.response_key)
    }

    /// Signs in with [`LOGIN`](Self::LOGIN).
    pub async fn sign_in(self: &Arc<Self>) -> Result<Arc<PlaudAccount>> {
        let (email, password) = Self::LOGIN;
        let key = self.response_key();
        sign_in_with(self.clone(), email.into(), password.into(), key).await
    }

    /// Restores an account that uses this service.
    pub fn restore(self: &Arc<Self>, saved: Vec<u8>) -> Result<Arc<PlaudAccount>> {
        restore_with(self.clone(), saved)
    }

    /// Changes the user.
    pub fn set_account(&self, id: &str) {
        self.state().account = id.into();
    }

    /// Gives the user another key pair.
    pub fn change_key(&self) {
        self.state().key = key_pair(1);
    }

    /// Whether the user owns the recorder.
    pub fn set_bound(&self, is_bound: bool) {
        self.state().is_bound = is_bound;
    }

    /// Whether the user owns the recorder.
    pub fn is_bound(&self) -> bool {
        self.state().is_bound
    }

    /// Publishes a firmware.
    pub fn set_newest(&self, label: &str, build: u32) {
        self.state().newest = (label.into(), build);
    }

    /// Answers the next request whose path ends like this in another way.
    pub fn answer(&self, path: &'static str, reply: Reply) {
        self.state().replies.push((path, reply));
    }

    /// Answers the next request whose path ends like this with JSON.
    pub fn answer_json(&self, path: &'static str, json: &Value) {
        self.answer(path, Reply::Text(json.to_string()));
    }

    /// The method and the address of each request.
    pub fn requests(&self) -> Vec<String> {
        let state = self.state();
        state.seen.iter().map(|seen| seen.line.clone()).collect()
    }

    /// A header field of a request.
    pub fn header(&self, request: usize, name: &str) -> Option<String> {
        let state = self.state();
        let mut headers = state.seen.get(request)?.headers.iter();
        let header = headers.find(|(known, _)| *known == name);
        header.map(|(_, value)| value.clone())
    }

    /// The content of a request.
    pub fn body(&self, request: usize) -> Option<String> {
        let state = self.state();
        state.seen.get(request).map(|seen| seen.body.clone())
    }

    /// Encrypts a reply as a Fernet token.
    pub fn encrypt(&self, text: &str) -> String {
        let nonce: [u8; 16] = crate::random();
        let encryptor = cbc::Encryptor::<Aes128>::new_from_slices(&self.response_key[16..], &nonce);
        let hmac = Hmac::<Sha256>::new_from_slice(&self.response_key[..16]);
        let (Ok(encryptor), Ok(mut hmac)) = (encryptor, hmac) else {
            return String::new();
        };
        let mut token = vec![0x80];
        token.extend(1_700_000_000_u64.to_be_bytes());
        token.extend(nonce);
        token.extend(encryptor.encrypt_padded_vec::<Pkcs7>(text.as_bytes()));
        hmac.update(&token);
        token.extend(hmac.finalize().into_bytes());
        URL_SAFE.encode(token)
    }

    fn usual(state: &mut State, path: &str, body: &str) -> Value {
        let (_, action) = path.rsplit_once('/').unwrap_or_default();
        match action {
            "access-token" => {
                let form = "username=owner%40example.com&password=a+pass%26word&client_id=android";
                if body != form {
                    return json!({ "status": -1 });
                }
                json!({ "status": 0, "uid": state.account, "access_token": "simulated-token" })
            }
            "gen_key" => {
                let private = state.key.to_pkcs8_pem(LineEnding::LF);
                let public = state.key.as_public_key().to_public_key_pem(LineEnding::LF);
                let private = private.map(|pem| pem.to_string()).unwrap_or_default();
                json!({ "status": 0, "data": {
                    "public_key": public.unwrap_or_default(),
                    "private_key": private,
                }})
            }
            "sn-sign" => {
                let body: Value = serde_json::from_str(body).unwrap_or_default();
                let serial = body["sns"][0].as_str().unwrap_or_default();
                let signature = URL_SAFE.encode([7; 256]);
                json!({ "status": 0, "data": { "signature": { serial: signature } } })
            }
            "check-sn-info" => json!({ "status": 0, "data": { "is_bind": state.is_bound } }),
            "bind" => {
                state.is_bound = true;
                json!({ "status": 0 })
            }
            _ => json!({ "status": 0, "data_version": {
                "version_code": state.newest.0,
                "version_number": state.newest.1.to_string(),
            }}),
        }
    }
}

impl Http for Cloud {
    fn send(&self, request: &Request) -> Result<Response> {
        let mut state = self.state();
        state.seen.push(Seen {
            line: format!("{} {}", request.method, request.url),
            headers: request.headers.clone(),
            body: request.body.clone(),
        });
        let (path, _) = request.url.split_once('?').unwrap_or((&request.url, ""));
        let mut replies = state.replies.iter();
        let special = replies.position(|(end, _)| path.ends_with(end));
        match special.map(|index| state.replies.remove(index).1) {
            Some(Reply::Unreachable) => Err(RecorderError::Platform {
                reason: "the simulated network is down".into(),
            }),
            Some(Reply::Http(status)) => Ok(Response {
                status,
                body: String::new(),
            }),
            Some(Reply::Text(body)) => Ok(Response { status: 200, body }),
            None => {
                let mut body = Self::usual(&mut state, path, &request.body).to_string();
                let wants_encryption = |(name, _): &(&str, String)| *name == "X-Encrypt-Response";
                if request.headers.iter().any(wants_encryption) {
                    body = self.encrypt(&body);
                }
                Ok(Response { status: 200, body })
            }
        }
    }
}
