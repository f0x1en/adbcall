//! Turns one JSON-RPC request into a call on a phone.

use std::time::Duration;

use adbcall_core::Shell;
use adbcall_core::contacts::Store;
use adbcall_proto::methods as m;
use adbcall_proto::rpc::{RpcError, code};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::devices::Devices;

// one arm per RPC method: a flat routing table reads better than one split across helpers
#[allow(clippy::too_many_lines)]
/// Run `method` with `params`. `events.subscribe` is handled by the connection, not here.
///
/// # Errors
/// An [`RpcError`] with a code from [`code`].
pub async fn handle<S>(devices: &Devices<S>, method: &str, params: Value) -> Result<Value, RpcError>
where
    S: Shell + Send + Sync + 'static,
{
    match method {
        m::DEVICES_LIST => json(devices.list().await),
        m::PHONE_INFO => {
            let p: m::Target = parse(params)?;
            json(devices.pick(p.device.as_deref()).await?.info())
        }
        m::PHONE_STATUS => {
            let p: m::Target = parse(params)?;
            let (serial, phone) = devices.pick_serial(p.device.as_deref()).await?;
            let wireless = serial.contains(':') || serial.contains("._adb-tls-connect.");
            json(m::PhoneStatus {
                link: if wireless { "wifi" } else { "usb" }.into(),
                serial,
                status: phone.status().await.map_err(rpc)?,
            })
        }
        m::SIMS_LIST => {
            let p: m::Target = parse(params)?;
            json(
                devices
                    .pick(p.device.as_deref())
                    .await?
                    .sims()
                    .await
                    .map_err(rpc)?,
            )
        }
        m::SMS_LIST => {
            let p: m::SmsList = parse(params)?;
            json(
                devices
                    .pick(p.device.as_deref())
                    .await?
                    .sms(p.limit)
                    .await
                    .map_err(rpc)?,
            )
        }
        m::SMS_THREAD => {
            let p: m::SmsThread = parse(params)?;
            let phone = devices.pick(p.device.as_deref()).await?;
            json(phone.sms_thread(p.thread_id, p.limit).await.map_err(rpc)?)
        }
        m::SMS_SEND => {
            let p: m::SmsSend = parse(params)?;
            let phone = devices.pick(p.device.as_deref()).await?;
            let wait = Duration::from_secs(p.wait_secs.min(300));
            json(
                phone
                    .send_sms(&p.to, &p.text, p.slot, wait)
                    .await
                    .map_err(rpc)?,
            )
        }
        m::CALLS_LIST => {
            let p: m::Limit = parse(params)?;
            json(
                devices
                    .pick(p.device.as_deref())
                    .await?
                    .calls(p.limit)
                    .await
                    .map_err(rpc)?,
            )
        }
        m::CALLS_STATE => {
            let p: m::Target = parse(params)?;
            json(
                devices
                    .pick(p.device.as_deref())
                    .await?
                    .call_states()
                    .await
                    .map_err(rpc)?,
            )
        }
        m::NOTIFICATIONS_LIST => {
            let p: m::Target = parse(params)?;
            json(
                devices
                    .pick(p.device.as_deref())
                    .await?
                    .notifications()
                    .await
                    .map_err(rpc)?,
            )
        }
        m::CALLS_DIAL => {
            let p: m::Dial = parse(params)?;
            let phone = devices.pick(p.device.as_deref()).await?;
            json(phone.dial(&p.number, p.slot).await.map_err(rpc)?)
        }
        m::CALLS_ANSWER => {
            let p: m::Target = parse(params)?;
            json(
                devices
                    .pick(p.device.as_deref())
                    .await?
                    .answer()
                    .await
                    .map_err(rpc)?,
            )
        }
        m::CALLS_HANG_UP => {
            let p: m::Target = parse(params)?;
            json(
                devices
                    .pick(p.device.as_deref())
                    .await?
                    .hang_up()
                    .await
                    .map_err(rpc)?,
            )
        }
        m::CONTACTS_LIST => {
            let p: m::Target = parse(params)?;
            json(
                devices
                    .pick(p.device.as_deref())
                    .await?
                    .contacts()
                    .await
                    .map_err(rpc)?,
            )
        }
        m::CONTACTS_ADD => {
            let p: m::ContactAdd = parse(params)?;
            let phone = devices.pick(p.device.as_deref()).await?;
            if p.more_numbers.is_empty() {
                json(
                    phone
                        .add_contact(p.store, &p.name, &p.number)
                        .await
                        .map_err(rpc)?,
                )
            } else if p.store == Store::Phone {
                let numbers: Vec<&str> = std::iter::once(p.number.as_str())
                    .chain(p.more_numbers.iter().map(String::as_str))
                    .collect();
                json(
                    phone
                        .add_phone_contact(&p.name, &numbers)
                        .await
                        .map_err(rpc)?,
                )
            } else {
                Err(RpcError::new(
                    code::INVALID_PARAMS,
                    "a SIM contact has one number".to_owned(),
                ))
            }
        }
        m::CONTACTS_EDIT => {
            let p: m::ContactEdit = parse(params)?;
            let phone = devices.pick(p.device.as_deref()).await?;
            json(
                phone
                    .edit_contact(&p.contact, &p.name, &p.number)
                    .await
                    .map_err(rpc)?,
            )
        }
        m::CONTACTS_DELETE => {
            let p: m::ContactDelete = parse(params)?;
            let phone = devices.pick(p.device.as_deref()).await?;
            json(phone.delete_contact(&p.contact).await.map_err(rpc)?)
        }
        m::URL_OPEN => {
            let p: m::UrlOpen = parse(params)?;
            let phone = devices.pick(p.device.as_deref()).await?;
            json(phone.open_url(&p.url).await.map_err(rpc)?)
        }
        other => Err(RpcError::new(
            code::METHOD_NOT_FOUND,
            format!("unknown method {other:?}"),
        )),
    }
}

fn parse<T: DeserializeOwned>(params: Value) -> Result<T, RpcError> {
    // a missing params member means "no parameters"
    let params = if params.is_null() {
        Value::Object(serde_json::Map::new())
    } else {
        params
    };
    serde_json::from_value(params).map_err(|e| RpcError::new(code::INVALID_PARAMS, e.to_string()))
}

fn json<T: Serialize>(value: T) -> Result<Value, RpcError> {
    serde_json::to_value(value).map_err(|e| RpcError::new(code::INTERNAL_ERROR, e.to_string()))
}

/// Map a phone error to an RPC error code.
#[allow(clippy::needless_pass_by_value)] // by value so it can be passed to `map_err` directly
fn rpc(e: adbcall_core::Error) -> RpcError {
    use adbcall_core::Error as E;
    let c = match &e {
        E::Unsupported(_) => code::UNSUPPORTED,
        E::Rejected(_) => code::REJECTED,
        E::Invalid(_) => code::INVALID_INPUT,
        _ => code::PHONE_ERROR,
    };
    RpcError::new(c, e.to_string())
}
