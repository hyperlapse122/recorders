//! The owner's account, and what a session needs from it.

mod fernet;
mod http;
mod reply;

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use base64::{
    Engine, alphabet,
    engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig},
};
use recorders_core::{RecorderError, Result};
use rsa::{
    PrivateKey,
    pkcs8::{DecodePrivateKey, EncodePrivateKey},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use url::Url;
use zeroize::{Zeroize, Zeroizing};

use crate::invalid;
use fernet::ResponseKey;
use http::Network;
#[cfg(feature = "_testing")]
pub use http::Response;
pub use http::{Http, Request};
use reply::Reply;

const FIRST_ORIGIN: &str = "https://api.plaud.ai";
/// The account lives in another region, whose address follows.
const OTHER_REGION: i64 = -302;
/// The application version that the firmware query wants to know.
const APP_VERSION: &str = "4.8.0";

const fn engine(alphabet: &alphabet::Alphabet) -> GeneralPurpose {
    let config = GeneralPurposeConfig::new();
    GeneralPurpose::new(
        alphabet,
        config.with_decode_padding_mode(DecodePaddingMode::Indifferent),
    )
}
const STANDARD: GeneralPurpose = engine(&alphabet::STANDARD);
const URL_SAFE: GeneralPurpose = engine(&alphabet::URL_SAFE);

/// The service uses both alphabets, with and without padding.
fn decode_base64(text: &str) -> Option<Vec<u8>> {
    let text: String = text.split_whitespace().collect();
    let text = Zeroizing::new(text);
    let decoded = STANDARD.decode(&*text);
    decoded.or_else(|_| URL_SAFE.decode(&*text)).ok()
}

/// Signs in to the owner's Plaud account.
///
/// `response_key` opens the encrypted replies of the account service: 32 bytes
/// in base64url. This crate does not contain one. The password is used for
/// this call only.
///
/// Fails with `Unauthorized` or `Refused` when the service rejects the sign-in,
/// and with `Platform` when it cannot be reached.
// Not a constructor: UniFFI 0.33 does not rename the error type of one.
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub async fn plaud_sign_in(
    email: String,
    password: String,
    response_key: String,
) -> Result<Arc<PlaudAccount>> {
    sign_in_with(Arc::new(Network), email, password, response_key).await
}

/// Restores an account from the bytes of [`PlaudAccount::save`]. Needs no network.
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn plaud_restore_account(saved: Vec<u8>) -> Result<Arc<PlaudAccount>> {
    restore_with(Arc::new(Network), saved)
}

/// [`plaud_sign_in`] over another transport.
pub async fn sign_in_with(
    http: Arc<dyn Http>,
    email: String,
    password: String,
    response_key: String,
) -> Result<Arc<PlaudAccount>> {
    let email = Zeroizing::new(email);
    let password = Zeroizing::new(password);
    let response_key_text = Zeroizing::new(response_key);
    let response_key = ResponseKey::parse(&response_key_text)?;
    let form = Zeroizing::new(
        url::form_urlencoded::Serializer::new(String::new())
            .append_pair("username", &email)
            .append_pair("password", &password)
            .append_pair("client_id", "android")
            .finish(),
    );
    let mut service = Service {
        http,
        origin: origin(FIRST_ORIGIN)?,
        token: Zeroizing::default(),
        response_key,
        response_key_text,
    };
    let mut reply = service.request_token(&form).await?;
    if reply.status == OTHER_REGION {
        service.origin = origin(&reply.region()?)?;
        reply = service.request_token(&form).await?;
        if reply.status == OTHER_REGION {
            return Err(invalid("the account service named a second region"));
        }
    }
    let (id, token) = reply.accepted()?.sign_in()?;
    service.token = token;
    let reply = service.post("/device-app/e2ee/gen_key", None, true).await?;
    let key = reply.key_pair()?;
    Ok(Arc::new(PlaudAccount {
        id,
        key,
        service,
        device: Mutex::default(),
    }))
}

/// [`plaud_restore_account`] over another transport.
pub fn restore_with(http: Arc<dyn Http>, saved: Vec<u8>) -> Result<Arc<PlaudAccount>> {
    let saved = Zeroizing::new(saved);
    let broken = || invalid("the saved account is damaged");
    let mut saved: Saved = serde_json::from_slice(&saved).map_err(|_| broken())?;
    if saved.format != 1 || saved.account_id.trim().is_empty() || !is_token(&saved.access_token) {
        return Err(broken());
    }
    let key = decode_base64(&saved.private_key)
        .map(Zeroizing::new)
        .and_then(|der| PrivateKey::from_pkcs8_der(&der).ok())
        .ok_or_else(broken)?;
    let device = saved.device.take();
    if device.as_ref().is_some_and(|device| {
        device.serial.len() != 16
            || !device.serial.bytes().all(|byte| byte.is_ascii_hexdigit())
            || device.signature.is_empty()
    }) {
        return Err(broken());
    }
    Ok(Arc::new(PlaudAccount {
        id: std::mem::take(&mut saved.account_id),
        key,
        service: Service {
            http,
            origin: origin(&saved.api_origin)?,
            token: Zeroizing::new(std::mem::take(&mut saved.access_token)),
            response_key: ResponseKey::parse(&saved.response_key)?,
            response_key_text: Zeroizing::new(std::mem::take(&mut saved.response_key)),
        },
        device: Mutex::new(device),
    }))
}

/// The owner's Plaud account: the credentials that a Note Pro asks for, and the
/// key that opens its recordings.
#[cfg_attr(feature = "uniffi", derive(uniffi::Object))]
pub struct PlaudAccount {
    id: String,
    key: PrivateKey,
    service: Service,
    /// The recorder that connected last.
    device: Mutex<Option<Device>>,
}

impl std::fmt::Debug for PlaudAccount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlaudAccount").finish_non_exhaustive()
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Device {
    serial: String,
    signature: Vec<u8>,
}

#[derive(Serialize, Deserialize)]
struct Saved {
    format: u8,
    account_id: String,
    /// PKCS#8 DER in base64.
    private_key: String,
    api_origin: String,
    access_token: String,
    response_key: String,
    device: Option<Device>,
}

impl Drop for Saved {
    fn drop(&mut self) {
        self.private_key.zeroize();
        self.access_token.zeroize();
        self.response_key.zeroize();
    }
}

#[cfg_attr(feature = "uniffi", uniffi::export)]
impl PlaudAccount {
    /// Returns everything that [`plaud_restore_account`] needs, the private key
    /// and the access token included. Keep it in the platform's secure storage.
    ///
    /// Save again after a connection to a new recorder. The bytes then have the
    /// recorder's signature, with which it connects without a network.
    pub fn save(&self) -> Result<Vec<u8>> {
        let key = self.key.to_pkcs8_der();
        let key = key.map_err(|_| invalid("the private key cannot be saved"))?;
        let saved = Saved {
            format: 1,
            account_id: self.id.clone(),
            private_key: STANDARD.encode(key.as_bytes()),
            api_origin: self.service.origin.to_string(),
            access_token: self.service.token.to_string(),
            response_key: self.service.response_key_text.to_string(),
            device: self.device().clone(),
        };
        serde_json::to_vec(&saved).map_err(|_| invalid("the account cannot be saved"))
    }

    /// The serial number of the recorder that connected last.
    pub fn last_serial(&self) -> Option<String> {
        self.device().as_ref().map(|device| device.serial.clone())
    }
}

/// For the driver.
impl PlaudAccount {
    fn device(&self) -> MutexGuard<'_, Option<Device>> {
        self.device.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn id(&self) -> &str {
        &self.id
    }

    pub(crate) fn key(&self) -> &PrivateKey {
        &self.key
    }

    /// The signature that the recorder checks: the saved one, or a new one from
    /// the service.
    pub(crate) async fn signature(&self, serial: &str) -> Result<Vec<u8>> {
        let saved = self.device().clone();
        match saved {
            Some(device) if device.serial == serial => Ok(device.signature),
            _ => {
                let path = "/device-app/device/sn-sign";
                let body = json!({ "sns": [serial] });
                let reply = self.service.post(path, Some(body), true).await?;
                reply.signature(serial)
            }
        }
    }

    pub(crate) fn remember(&self, serial: &str, signature: Vec<u8>) {
        *self.device() = Some(Device {
            serial: serial.to_owned(),
            signature,
        });
    }

    /// Makes this account the owner of a recorder, unless it is that already.
    pub(crate) async fn register(&self, serial: &str, firmware: u32) -> Result<()> {
        let model = model(serial)?;
        let body = json!({ "sn": serial, "model": model });
        let path = "/device-app/device/check-sn-info";
        if self.service.post(path, Some(body), false).await?.bound()? {
            return Ok(());
        }
        let body = json!({
            "sn": serial,
            "name": crate::MODEL,
            "model": model,
            "version_number": firmware.to_string(),
        });
        let path = "/device-app/device/bind";
        self.service.post(path, Some(body), false).await?;
        Ok(())
    }

    /// The version of a newer firmware, if the service offers one.
    pub(crate) async fn newer_firmware(
        &self,
        serial: &str,
        installed: u32,
    ) -> Result<Option<String>> {
        let mut url = self.service.origin.clone();
        url.set_path("/device-app/device/version");
        url.path_segments_mut()
            .map_err(|()| invalid("the address of the account service is damaged"))?
            .push(model(serial)?);
        url.query_pairs_mut()
            .append_pair("version_code", &format!("V{installed}"));
        let header = ("app-versionNumber", APP_VERSION.to_owned());
        let reply = self
            .service
            .send("GET", url, vec![header], String::new(), false)
            .await?;
        let (label, build) = reply.accepted()?.version()?;
        Ok((build > installed).then_some(label))
    }
}

/// The account service knows a product by the start of its serial numbers.
fn model(serial: &str) -> Result<&str> {
    let model = serial.get(..3);
    model.ok_or_else(|| invalid("the serial number is too short"))
}

fn is_token(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_graphic())
}

/// Accepts the addresses that the token may be sent to.
fn origin(text: &str) -> Result<Url> {
    let is_allowed = |url: &Url| {
        url.scheme() == "https"
            && url
                .host_str()
                .is_some_and(|host| host.ends_with(".plaud.ai"))
            && url.port().is_none()
            && url.username().is_empty()
            && url.password().is_none()
            && url.path() == "/"
            && url.query().is_none()
            && url.fragment().is_none()
    };
    Url::parse(text)
        .ok()
        .filter(is_allowed)
        .ok_or_else(|| invalid("the account service named an address outside plaud.ai"))
}

struct Service {
    http: Arc<dyn Http>,
    origin: Url,
    /// Empty before the sign-in.
    token: Zeroizing<String>,
    response_key: ResponseKey,
    response_key_text: Zeroizing<String>,
}

impl Service {
    fn url(&self, path: &str) -> Url {
        let mut url = self.origin.clone();
        url.set_path(path);
        url
    }

    async fn request_token(&self, form: &str) -> Result<Reply> {
        let url = self.url("/user-app/no-auth/auth/access-token");
        let kind = ("Content-Type", "application/x-www-form-urlencoded".into());
        self.send("POST", url, vec![kind], form.to_owned(), false)
            .await
    }

    async fn post(
        &self,
        path: &str,
        body: Option<serde_json::Value>,
        encrypted: bool,
    ) -> Result<Reply> {
        let mut headers = Vec::new();
        if encrypted {
            headers.push(("X-Encrypt-Response", "1".into()));
        }
        if body.is_some() {
            headers.push(("Content-Type", "application/json".into()));
        }
        let body = body.map(|body| body.to_string()).unwrap_or_default();
        self.send("POST", self.url(path), headers, body, encrypted)
            .await?
            .accepted()
    }

    async fn send(
        &self,
        method: &'static str,
        url: Url,
        mut headers: Vec<(&'static str, String)>,
        body: String,
        encrypted: bool,
    ) -> Result<Reply> {
        headers.push(("Accept", "application/json".into()));
        if !self.token.is_empty() {
            headers.push(("Authorization", format!("Bearer {}", *self.token)));
        }
        let request = Request {
            method,
            url: url.into(),
            headers,
            body,
        };
        let response = http::send(&self.http, request).await?;
        match response.status {
            200..300 => {}
            401 => return Err(RecorderError::Unauthorized),
            status => {
                return Err(RecorderError::Platform {
                    reason: format!("the account service answered with HTTP status {status}"),
                });
            }
        }
        let text = response.body.trim();
        // An error arrives as plain JSON, also when the request asks for encryption.
        if !encrypted || text.starts_with('{') {
            return Reply::read(text.as_bytes());
        }
        let token = if text.starts_with('"') {
            serde_json::from_str(text).map_err(|_| invalid("the reply is not JSON"))?
        } else {
            text.to_owned()
        };
        Reply::read(&self.response_key.open(&token)?)
    }
}
