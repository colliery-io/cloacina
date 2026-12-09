/*
 *  Copyright 2026 Colliery Software
 *
 *  Licensed under the Apache License, Version 2.0 (the "License");
 *  you may not use this file except in compliance with the License.
 *  You may obtain a copy of the License at
 *
 *      http://www.apache.org/licenses/LICENSE-2.0
 *
 *  Unless required by applicable law or agreed to in writing, software
 *  distributed under the License is distributed on an "AS IS" BASIS,
 *  WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
 *  See the License for the specific language governing permissions and
 *  limitations under the License.
 */

//! The JSON body of a route, with the [`ApiError`] envelope for a body that
//! the server cannot read (CLOACINA-T-1240).
//!
//! A handler takes [`ApiJson<T>`] in place of `axum::Json<T>`. Some bodies
//! get `400 invalid_request`, as on the key routes. These are bad JSON, a value
//! of the wrong type, a missing field, and a body with no JSON content type. A body
//! over the limit gets `413 body_too_large`.

use axum::{
    Json,
    extract::{FromRequest, Request, rejection::JsonRejection},
    http::StatusCode,
};

use crate::routes::error::ApiError;

/// A JSON request body. A body the server cannot read gets the envelope.
#[derive(Debug, Clone, Copy, Default)]
pub struct ApiJson<T>(pub T);

impl<T, S> FromRequest<S> for ApiJson<T>
where
    Json<T>: FromRequest<S, Rejection = JsonRejection>,
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        match Json::<T>::from_request(req, state).await {
            Ok(Json(value)) => Ok(ApiJson(value)),
            Err(rejection) => Err(body_error(&rejection)),
        }
    }
}

/// The envelope for a body that the server cannot read.
pub fn body_error(rejection: &JsonRejection) -> ApiError {
    let status = rejection.status();
    if status == StatusCode::PAYLOAD_TOO_LARGE {
        return ApiError::new(
            status,
            "body_too_large",
            format!(
                "the request body is larger than the limit of this server, {} bytes",
                crate::upload_limit::max_request_body_bytes()
            ),
        );
    }
    ApiError::bad_request("invalid_request", rejection.body_text())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, body::Body, extract::DefaultBodyLimit, routing::post};
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    #[derive(serde::Deserialize)]
    struct Sample {
        #[allow(dead_code)] // Read only by serde.
        name: String,
    }

    async fn sample(ApiJson(_): ApiJson<Sample>) -> StatusCode {
        StatusCode::NO_CONTENT
    }

    async fn send(content_type: Option<&str>, body: String) -> (StatusCode, serde_json::Value) {
        let app = Router::new()
            .route("/sample", post(sample))
            .layer(DefaultBodyLimit::max(64));
        let mut req = axum::http::Request::builder().method("POST").uri("/sample");
        if let Some(content_type) = content_type {
            req = req.header("Content-Type", content_type);
        }
        let response = app
            .oneshot(req.body(Body::from(body)).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body = serde_json::from_slice(&bytes).unwrap_or(serde_json::json!({}));
        (status, body)
    }

    fn assert_envelope(got: (StatusCode, serde_json::Value), status: StatusCode, code: &str) {
        let (got_status, body) = got;
        assert_eq!(got_status, status, "body {body}");
        assert_eq!(body["code"], code, "body {body}");
        assert!(body["error"].as_str().is_some_and(|e| !e.is_empty()));
    }

    #[tokio::test]
    async fn a_readable_body_reaches_the_handler() {
        let (status, _) = send(Some("application/json"), r#"{"name": "a"}"#.into()).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
    }

    #[tokio::test]
    async fn bad_json_is_400_invalid_request() {
        let got = send(Some("application/json"), "{not json".into()).await;
        assert_envelope(got, StatusCode::BAD_REQUEST, "invalid_request");
    }

    #[tokio::test]
    async fn a_wrong_type_is_400_invalid_request() {
        let got = send(Some("application/json"), r#"{"name": 5}"#.into()).await;
        assert_envelope(got, StatusCode::BAD_REQUEST, "invalid_request");
    }

    #[tokio::test]
    async fn a_missing_field_is_400_invalid_request() {
        let got = send(Some("application/json"), "{}".into()).await;
        assert_envelope(got, StatusCode::BAD_REQUEST, "invalid_request");
    }

    #[tokio::test]
    async fn no_json_content_type_is_400_invalid_request() {
        let got = send(None, r#"{"name": "a"}"#.into()).await;
        assert_envelope(got, StatusCode::BAD_REQUEST, "invalid_request");
    }

    #[tokio::test]
    async fn a_body_over_the_limit_is_413_body_too_large() {
        let body = format!(r#"{{"name": "{}"}}"#, "a".repeat(100));
        let got = send(Some("application/json"), body).await;
        assert_envelope(got, StatusCode::PAYLOAD_TOO_LARGE, "body_too_large");
    }
}
