//! Compatibility fixes for JSON-RPC remote procedure calls.
//!
//! These fixes are applied at the JSON-RPC call level,
//! after the RPC request is parsed and split into calls.

use jsonrpsee::{
    server::middleware::rpc::{layer::ResponseFuture, RpcServiceT},
    MethodResponse,
};
use jsonrpsee_types::ErrorObject;

/// JSON-RPC [`FixRpcResponseMiddleware`] with compatibility workarounds.
///
/// This middleware makes the following changes to JSON-RPC calls:
///
/// ## Make RPC framework response codes match `zcashd`
///
/// [`jsonrpsee_types`] returns specific error codes while parsing requests:
/// <https://docs.rs/jsonrpsee-types/latest/jsonrpsee_types/error/enum.ErrorCode.html>
///
/// But these codes are different from `zcashd`, and some RPC clients rely on the exact code.
/// Specifically, the [`jsonrpsee_types::error::INVALID_PARAMS_CODE`] is different:
/// <https://docs.rs/jsonrpsee-types/latest/jsonrpsee_types/error/constant.INVALID_PARAMS_CODE.html>
///
/// Only the code changes: the error's message and `data` are passed through to the caller.
#[derive(Clone)]
pub struct FixRpcResponseMiddleware<S> {
    service: S,
}

impl<S> FixRpcResponseMiddleware<S> {
    /// Create a new `FixRpcResponseMiddleware` with the given `service`.
    pub fn new(service: S) -> Self {
        Self { service }
    }
}

impl<'a, S> RpcServiceT<'a> for FixRpcResponseMiddleware<S>
where
    S: RpcServiceT<'a> + Send + Sync + Clone + 'static,
{
    type Future = ResponseFuture<futures::future::BoxFuture<'a, jsonrpsee::MethodResponse>>;

    fn call(&self, request: jsonrpsee::types::Request<'a>) -> Self::Future {
        let service = self.service.clone();
        ResponseFuture::future(Box::pin(async move {
            let response = service.call(request).await;
            if response.is_error() {
                let original_error_code = response
                    .as_error_code()
                    .expect("response should have an error code");
                if original_error_code == jsonrpsee_types::ErrorCode::InvalidParams.code() {
                    let new_error_code = crate::server::error::LegacyCode::Misc.into();
                    tracing::debug!(
                        "Replacing RPC error: {original_error_code} with {new_error_code}"
                    );
                    let json: serde_json::Value =
                        serde_json::from_str(response.into_parts().0.as_str())
                            .expect("response string should be valid json");
                    let id = match &json["id"] {
                        serde_json::Value::Null => Some(jsonrpsee::types::Id::Null),
                        serde_json::Value::Number(n) => {
                            n.as_u64().map(jsonrpsee::types::Id::Number)
                        }
                        serde_json::Value::String(s) => Some(jsonrpsee::types::Id::Str(s.into())),
                        _ => None,
                    }
                    .expect("response json should have an id");

                    return MethodResponse::error(
                        id,
                        ErrorObject::owned(
                            new_error_code,
                            json.get("error")
                                .and_then(|v| v.get("message"))
                                .and_then(|m| m.as_str())
                                .unwrap_or("Invalid params"),
                            json.get("error").and_then(|v| v.get("data")),
                        ),
                    );
                }
            }
            response
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A service that fails every call with `InvalidParams` carrying `data`.
    #[derive(Clone)]
    struct InvalidParams {
        data: Option<&'static str>,
    }

    impl<'a> RpcServiceT<'a> for InvalidParams {
        type Future = futures::future::Ready<MethodResponse>;

        fn call(&self, request: jsonrpsee::types::Request<'a>) -> Self::Future {
            futures::future::ready(MethodResponse::error(
                request.id,
                ErrorObject::owned(
                    jsonrpsee_types::ErrorCode::InvalidParams.code(),
                    "Invalid params",
                    self.data,
                ),
            ))
        }
    }

    async fn error_returned_for(data: Option<&'static str>) -> serde_json::Value {
        let request =
            serde_json::from_str(r#"{"jsonrpc":"2.0","id":1,"method":"test","params":[]}"#)
                .expect("request is valid json-rpc");
        let response = FixRpcResponseMiddleware::new(InvalidParams { data })
            .call(request)
            .await;
        let json: serde_json::Value =
            serde_json::from_str(response.into_parts().0.as_str()).expect("response is valid json");

        json["error"].clone()
    }

    #[tokio::test]
    async fn rewriting_invalid_params_keeps_the_error_data() {
        let error = error_returned_for(Some("invalid finalizer address")).await;

        assert_eq!(
            error["code"],
            i32::from(crate::server::error::LegacyCode::Misc)
        );
        assert_eq!(error["message"], "Invalid params");
        assert_eq!(error["data"], "invalid finalizer address");
    }

    #[tokio::test]
    async fn rewriting_invalid_params_without_data_adds_none() {
        let error = error_returned_for(None).await;

        assert_eq!(error.get("data"), None);
    }
}
