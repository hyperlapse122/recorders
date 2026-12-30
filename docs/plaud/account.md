# Plaud Note Pro: account service

A Note Pro needs three things from its owner's account: a signature of its serial number, the account id, and the account's RSA key pair. The key pair also opens the recordings. This page describes the unofficial HTTPS API that supplies them. Use it only with accounts and recorders that you own or may manage.

## Requests

| Purpose | Request |
| --- | --- |
| Sign in | `POST /user-app/no-auth/auth/access-token` with the form fields `username`, `password`, and `client_id=android` |
| Get the RSA key pair | `POST /device-app/e2ee/gen_key` |
| Sign a serial number | `POST /device-app/device/sn-sign` with `{"sns":["<serial>"]}` |
| Read whether a recorder is registered | `POST /device-app/device/check-sn-info` with `sn` and `model` |
| Register a recorder | `POST /device-app/device/bind` with `sn`, `name`, `model`, and `version_number` as a decimal string |
| Look up the newest firmware | `GET /device-app/device/version/<model>?version_code=V<build>` with the header `app-versionNumber: 4.8.0` |

The model is the first three digits of the serial number.

Every reply is JSON with a `status`, where 0 is success. HTTP status 401 and `status` 401 both mean that the access token or the password is not valid.

### Sign-in

Sign-in starts at `https://api.plaud.ai`. A reply with the status -302 names the origin of another region in `data.domains.api`. The driver follows one such change, and only to an HTTPS subdomain of `plaud.ai` on the default port, because the password goes there next. It never follows an HTTP redirect.

The reply has the account id in `uid` and the token in `access_token`. Later requests carry it as a bearer token.

### Encrypted replies

The key pair and the signature are requested with `X-Encrypt-Response: 1`. The reply is then a [Fernet](https://github.com/fernet/spec/blob/master/Spec.md) token, plain or as a JSON string. A 32-byte response key in base64url opens it. The application supplies this key. An error arrives as plain JSON all the same.

The key pair is in `data` as `public_key` and `private_key` in PEM, or as `public_key_base64` and `private_key_base64` with the PEM in base64. The driver checks that the two belong together. The signature is in `data.signature.<serial>` in base64.

### Firmware

The reply has `version_code` (a label) and `version_number` (the build, as a number or a string) in `data_version` or `data`. The service answers with the installed version when there is no newer one, so the driver compares the builds. It ignores the download address in the same reply. This project does not download or install firmware.

## What the driver keeps

| Value | Needed for |
| --- | --- |
| Account id, RSA private key | Every connection, every recording |
| Signature of the last recorder | A connection without a network |
| Origin and access token | A new recorder, registration, firmware lookup |
| Response key | A new recorder |

`PlaudAccount::save` returns all of it as bytes for the platform's secure storage. The driver writes nothing itself. The password is wiped after the sign-in and not kept. Buffers with secrets are wiped when they are dropped. Copies inside the TLS and JSON libraries are not.

Each request runs on a thread of its own, takes at most 30 seconds, and reads at most 1 MiB.

## Registration

The driver registers a recorder only when it advertises that it has no owner and the application asked for `IfUnregistered::Register`. It asks the service for the current state first, so that a repeated attempt does not register twice. The recorder itself accepts the first account that connects.

It is unknown whether the service returns the same key pair after a later sign-in. If it does not, the new key does not open older recordings, so keep the saved account.
