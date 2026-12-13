// SPDX-License-Identifier: MIT OR Apache-2.0
use matrix_sdk_crypto::{OlmMachine, types::requests::AnyOutgoingRequest};
use ruma::api::client::{
    keys::{claim_keys, get_keys, upload_keys, upload_signatures},
    to_device::send_event_to_device,
};
use ruma::api::{
    IncomingResponseExt, MatrixVersion, OutgoingRequest, OutgoingRequestExt, SupportedVersions,
    auth_scheme::{AuthScheme, SendAccessToken},
    path_builder::VersionHistory,
};
use serde_json::{Value, json};

#[derive(Clone, Copy)]
pub enum Kind {
    Upload,
    Query,
    Claim,
    Device,
    Signatures,
}
pub fn wire<R>(id: &str, request: R) -> Result<Value, &'static str>
where
    R: OutgoingRequest<PathBuilder = VersionHistory>,
    for<'a> R::Authentication: AuthScheme<Input<'a> = SendAccessToken<'a>>,
{
    let versions = SupportedVersions {
        versions: [MatrixVersion::V1_11].into(),
        features: Default::default(),
    };
    let http = request
        .try_into_http_request::<Vec<u8>>(
            "https://example.invalid",
            SendAccessToken::Always("placeholder"),
            std::borrow::Cow::Borrowed(&versions),
        )
        .map_err(|_| "REQUEST")?;
    let body = if http.body().is_empty() {
        json!({})
    } else {
        serde_json::from_slice(http.body()).map_err(|_| "REQUEST")?
    };
    Ok(
        json!({"id":id, "method":http.method().as_str(), "path":http.uri().path_and_query().ok_or("REQUEST")?.as_str(), "body":body}),
    )
}
pub fn outgoing(id: &str, request: &AnyOutgoingRequest) -> Result<(Kind, Value), &'static str> {
    match request {
        AnyOutgoingRequest::KeysUpload(r) => Ok((Kind::Upload, wire(id, r.clone())?)),
        AnyOutgoingRequest::KeysQuery(r) => {
            let mut req = get_keys::v3::Request::new();
            req.device_keys = r.device_keys.clone();
            req.timeout = r.timeout;
            Ok((Kind::Query, wire(id, req)?))
        }
        AnyOutgoingRequest::KeysClaim(r) => Ok((Kind::Claim, wire(id, r.clone())?)),
        AnyOutgoingRequest::ToDeviceRequest(r) => Ok((Kind::Device, device(r)?)),
        AnyOutgoingRequest::SignatureUpload(r) => Ok((Kind::Signatures, wire(id, r.clone())?)),
        _ => Err("UNSUPPORTED_REQUEST"),
    }
}
pub fn device(
    r: &matrix_sdk_crypto::types::requests::ToDeviceRequest,
) -> Result<Value, &'static str> {
    if r.event_type.to_string() != "m.room.encrypted" {
        return Err("UNSUPPORTED_REQUEST");
    }
    let req = send_event_to_device::v3::Request::new_raw(
        r.event_type.clone(),
        r.txn_id.clone(),
        r.messages.clone(),
    );
    wire(r.txn_id.as_str(), req)
}
pub async fn sent(
    machine: &OlmMachine,
    kind: Kind,
    id: &str,
    status: u16,
    body: &Value,
) -> Result<(), &'static str> {
    if !(200..300).contains(&status) {
        return Err("HTTP_STATUS");
    }
    let bytes = serde_json::to_vec(body).map_err(|_| "RESPONSE")?;
    let response = http::Response::builder()
        .status(status)
        .body(bytes.as_slice())
        .map_err(|_| "RESPONSE")?;
    let id: &ruma::TransactionId = id.into();
    macro_rules! acknowledge {
        ($t:ty) => {{
            let decoded = <$t>::try_from_http_response(response).map_err(|_| "RESPONSE")?;
            machine
                .mark_request_as_sent(&id, &decoded)
                .await
                .map_err(|_| "RESPONSE")
        }};
    }
    match kind {
        Kind::Upload => acknowledge!(upload_keys::v3::Response),
        Kind::Query => acknowledge!(get_keys::v3::Response),
        Kind::Claim => acknowledge!(claim_keys::v3::Response),
        Kind::Device => acknowledge!(send_event_to_device::v3::Response),
        Kind::Signatures => acknowledge!(upload_signatures::v3::Response),
    }
}
