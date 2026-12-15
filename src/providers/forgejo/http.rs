use crate::infra::http_client::{
    CONNECT_TIMEOUT, REQUEST_TIMEOUT, ScanBudget, fetch_with_budget, fetch_with_retry,
};
use crate::providers::api::PhasegentError;
use reqwest::blocking::{Client, RequestBuilder};
use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderValue};
use serde::de::DeserializeOwned;
use url::Url;

use super::config::ForgejoConfig;

pub struct ForgejoHttp {
    name: &'static str,
    client: Client,
    base: Url,
    authorization: HeaderValue,
}

impl ForgejoHttp {
    pub fn new(config: &ForgejoConfig, token: &str) -> Result<Self, PhasegentError> {
        let name = config.host.name();
        if token.trim().is_empty() {
            return Err(PhasegentError::auth(format!(
                "{name} credential is missing"
            )));
        }
        let mut authorization = HeaderValue::from_str(&format!("token {token}"))
            .map_err(|_| PhasegentError::auth(format!("invalid {name} credential")))?;
        authorization.set_sensitive(true);
        let client = Client::builder()
            .user_agent(format!("phasegent/{}", env!("CARGO_PKG_VERSION")))
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| {
                PhasegentError::config(format!("could not construct {name} HTTP client"))
            })?;
        let invalid = || PhasegentError::config(format!("invalid {name} API base"));
        let mut base = Url::parse(&config.api_base).map_err(|_| invalid())?;
        base.path_segments_mut()
            .map_err(|_| invalid())?
            .pop_if_empty()
            .extend(["api", "v1", "repos", config.owner(), config.repo()]);
        Ok(Self {
            name,
            client,
            base,
            authorization,
        })
    }

    pub fn request(
        &self,
        method: reqwest::Method,
        segments: &[&str],
    ) -> Result<RequestBuilder, PhasegentError> {
        let mut url = self.base.clone();
        url.path_segments_mut()
            .map_err(|_| PhasegentError::config(format!("invalid {} API base", self.name)))?
            .extend(segments.iter().copied());
        Ok(self
            .client
            .request(method, url)
            .header(AUTHORIZATION, self.authorization.clone()))
    }

    pub fn get<T: DeserializeOwned>(
        &self,
        request: RequestBuilder,
        operation: &str,
    ) -> Result<T, PhasegentError> {
        self.get_page(request, operation, ScanBudget::default())
            .map(|(value, _, _)| value)
    }

    pub fn get_optional<T: DeserializeOwned>(
        &self,
        request: RequestBuilder,
        operation: &str,
    ) -> Result<Option<T>, PhasegentError> {
        let (status, _, text) = fetch_with_retry(request, operation, |_| {
            format!("{} request failed", self.name)
        })?;
        if status == reqwest::StatusCode::NO_CONTENT {
            return Ok(None);
        }
        self.decode(status, &text, operation).map(Some)
    }

    /// Read one GET response together with its headers and raw body, reusing
    /// the existing retry, timeout and redaction path. Pagination needs the
    /// response metadata without a second request.
    pub fn get_page<T: DeserializeOwned>(
        &self,
        request: RequestBuilder,
        operation: &str,
        budget: ScanBudget,
    ) -> Result<(T, HeaderMap, String), PhasegentError> {
        let (status, headers, text) = fetch_with_budget(
            request,
            operation,
            |_| format!("{} request failed", self.name),
            budget,
        )?;
        Ok((self.decode(status, &text, operation)?, headers, text))
    }

    pub fn write<T: DeserializeOwned>(
        &self,
        request: RequestBuilder,
        operation: &str,
    ) -> Result<T, PhasegentError> {
        let response = request.send().map_err(|_| {
            PhasegentError::request(operation, format!("{} request failed", self.name))
        })?;
        let status = response.status();
        let text = response.text().map_err(|_| {
            PhasegentError::request(operation, format!("{} response read failed", self.name))
        })?;
        self.decode(status, &text, operation)
    }

    fn decode<T: DeserializeOwned>(
        &self,
        status: reqwest::StatusCode,
        text: &str,
        operation: &str,
    ) -> Result<T, PhasegentError> {
        if !status.is_success() {
            return Err(PhasegentError::Http {
                operation: operation.to_owned(),
                status: status.as_u16(),
                message: format!("{} request returned an error", self.name),
            });
        }
        serde_json::from_str(text).map_err(|_| PhasegentError::Decode {
            operation: operation.to_owned(),
            message: format!("invalid {} response", self.name),
        })
    }
}
