use std::collections::HashMap;

use recorders_core::{RecorderError, Result};
use rsa::{
    PrivateKey, PublicKey,
    pkcs1::{DecodeRsaPrivateKey, DecodeRsaPublicKey},
    pkcs8::{DecodePrivateKey, DecodePublicKey},
};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Map, Value};
use zeroize::Zeroizing;

use super::{decode_base64, is_token};
use crate::invalid;

/// A JSON reply of the account service.
#[derive(Deserialize)]
pub(super) struct Reply {
    pub(super) status: i64,
    #[serde(flatten)]
    fields: Map<String, Value>,
}

#[derive(Deserialize)]
struct KeyPair {
    public_key: Option<String>,
    public_key_base64: Option<String>,
    private_key: Option<String>,
    private_key_base64: Option<String>,
}

#[derive(Deserialize)]
struct Version {
    version_code: String,
    version_number: Value,
}

impl Reply {
    pub(super) fn read(json: &[u8]) -> Result<Self> {
        serde_json::from_slice(json)
            .map_err(|_| invalid("the account service did not answer with JSON"))
    }

    /// Fails when the service refused the request.
    pub(super) fn accepted(self) -> Result<Self> {
        match self.status {
            0 => Ok(self),
            401 => Err(RecorderError::Unauthorized),
            status => Err(RecorderError::Refused {
                reason: format!("the account service answered with status {status}"),
            }),
        }
    }

    fn field<T: DeserializeOwned>(&mut self, name: &str) -> Result<T> {
        self.fields
            .remove(name)
            .and_then(|value| serde_json::from_value(value).ok())
            .ok_or_else(|| invalid(format!("the reply of the account service lacks {name}")))
    }

    pub(super) fn region(mut self) -> Result<String> {
        #[derive(Deserialize)]
        struct Data {
            domains: HashMap<String, Value>,
        }
        let mut data: Data = self.field("data")?;
        match data.domains.remove("api") {
            Some(Value::String(address)) => Ok(address),
            _ => Err(invalid("the account service named no address")),
        }
    }

    /// The account id and the access token.
    pub(super) fn sign_in(mut self) -> Result<(String, Zeroizing<String>)> {
        let id: String = self.field("uid")?;
        let token = Zeroizing::new(self.field::<String>("access_token")?);
        if id.is_empty() || !is_token(&token) {
            return Err(invalid("the account service sent an unusable token"));
        }
        Ok((id, token))
    }

    pub(super) fn key_pair(mut self) -> Result<PrivateKey> {
        let pair: KeyPair = self.field("data")?;
        let public = pem(pair.public_key, pair.public_key_base64);
        let private = pem(pair.private_key, pair.private_key_base64);
        let public = public.and_then(|pem| {
            PublicKey::from_public_key_pem(pem.trim())
                .ok()
                .or_else(|| PublicKey::from_pkcs1_pem(pem.trim()).ok())
        });
        let private = private.and_then(|pem| {
            PrivateKey::from_pkcs8_pem(pem.trim())
                .ok()
                .or_else(|| PrivateKey::from_pkcs1_pem(pem.trim()).ok())
        });
        private
            .filter(|private| public.as_ref() == Some(private.as_public_key()))
            .ok_or_else(|| invalid("the account service sent an unusable key pair"))
    }

    pub(super) fn signature(mut self, serial: &str) -> Result<Vec<u8>> {
        #[derive(Deserialize)]
        struct Data {
            signature: HashMap<String, String>,
        }
        let data: Data = self.field("data")?;
        data.signature
            .get(serial)
            .and_then(|signature| decode_base64(signature))
            .filter(|signature| !signature.is_empty())
            .ok_or_else(|| invalid("the account service signed another serial number"))
    }

    pub(super) fn bound(mut self) -> Result<bool> {
        #[derive(Deserialize)]
        struct Data {
            #[serde(default)]
            is_bind: bool,
        }
        Ok(self.field::<Data>("data")?.is_bind)
    }

    /// The label and the build of the newest firmware.
    pub(super) fn version(mut self) -> Result<(String, u32)> {
        let name = match self.fields.get("data_version") {
            None | Some(Value::Null) => "data",
            Some(_) => "data_version",
        };
        let version: Version = self.field(name)?;
        let build = match version.version_number {
            Value::Number(number) => number.as_u64().and_then(|build| build.try_into().ok()),
            Value::String(text) => text.parse().ok(),
            _ => None,
        };
        let build = build.ok_or_else(|| invalid("the firmware version is not a number"))?;
        Ok((version.version_code, build))
    }
}

fn pem(pem: Option<String>, encoded: Option<String>) -> Option<Zeroizing<String>> {
    if let Some(pem) = pem {
        return Some(Zeroizing::new(pem));
    }
    let encoded = Zeroizing::new(encoded?);
    String::from_utf8(decode_base64(&encoded)?)
        .ok()
        .map(Zeroizing::new)
}
