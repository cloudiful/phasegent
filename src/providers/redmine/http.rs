use crate::infra::http_client::ScanBudget;
use crate::providers::api::PhasegentError;
use crate::providers::redmine::model::{
    RedmineCurrentUserResponse, RedmineErrorResponse, RedmineMembershipCollection, RedmineNewUser,
    RedmineNewUserFields, RedmineNewUserMembership, RedmineNewUserMembershipFields,
    RedmineRoleCollection, RedmineUpdateMembership, RedmineUpdateMembershipFields, RedmineUser,
    RedmineUserCollection, RedmineUserMembershipOutcome, RedmineUserResponse,
};
use reqwest::StatusCode;
use reqwest::blocking::{Client, RequestBuilder};
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderValue};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use url::Url;

use super::pagination::{MAX_PAGES, PAGE_SIZE, page_is_complete};

const MAX_ERROR_MESSAGE: usize = 512;

pub(crate) struct RedmineHttp {
    client: Client,
    api_base: String,
    api_key: String,
}

pub(crate) struct RedmineScan<'a> {
    http: &'a RedmineHttp,
    budget: ScanBudget,
}

impl RedmineScan<'_> {
    pub(crate) fn get<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, String)],
        operation: &str,
    ) -> Result<T, PhasegentError> {
        self.http
            .get_with_budget(path, query, operation, self.budget)
    }
}

impl RedmineHttp {
    pub(crate) fn new(api_base: String, api_key: String) -> Result<Self, PhasegentError> {
        let api_key = api_key.trim().to_owned();
        HeaderValue::from_str(&api_key).map_err(|_| {
            PhasegentError::auth("Redmine API key contains invalid header characters")
        })?;
        let client = crate::infra::http_client::build_client()
            .map_err(|error| PhasegentError::request("client build", error))?;
        Ok(Self {
            client,
            api_base,
            api_key,
        })
    }

    pub(crate) fn get<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, String)],
        operation: &str,
    ) -> Result<T, PhasegentError> {
        self.get_with_budget(path, query, operation, ScanBudget::default())
    }

    pub(super) fn get_with_budget<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, String)],
        operation: &str,
        budget: ScanBudget,
    ) -> Result<T, PhasegentError> {
        // Safe GET: retry on 429/502/503/504 and transport timeouts.
        let (status, text) = self.response_with_retry(
            self.client.get(self.endpoint(path)?).query(query),
            operation,
            budget,
        )?;
        if !status.is_success() {
            return Err(self.http_error(status, &text, operation));
        }
        serde_json::from_str(&text).map_err(|error| PhasegentError::Decode {
            operation: operation.to_owned(),
            message: self.redact(&error.to_string()),
        })
    }

    pub(crate) fn get_optional<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, String)],
        operation: &str,
    ) -> Result<Option<T>, PhasegentError> {
        // Safe GET with optional 404: retry policy applies, 404 is terminal.
        let (status, text) = self.response_with_retry(
            self.client.get(self.endpoint(path)?).query(query),
            operation,
            ScanBudget::default(),
        )?;
        if status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !status.is_success() {
            return Err(self.http_error(status, &text, operation));
        }
        serde_json::from_str(&text)
            .map(Some)
            .map_err(|error| PhasegentError::Decode {
                operation: operation.to_owned(),
                message: self.redact(&error.to_string()),
            })
    }

    pub(crate) fn post<T: DeserializeOwned, B: Serialize>(
        &self,
        path: &str,
        body: &B,
        operation: &str,
    ) -> Result<T, PhasegentError> {
        self.send(
            self.client
                .post(self.endpoint(path)?)
                .header(CONTENT_TYPE, "application/json")
                .json(body),
            operation,
        )
    }

    pub(crate) fn post_optional<T: DeserializeOwned, B: Serialize>(
        &self,
        path: &str,
        body: &B,
        operation: &str,
    ) -> Result<Option<T>, PhasegentError> {
        self.send_optional(
            self.client
                .post(self.endpoint(path)?)
                .header(CONTENT_TYPE, "application/json")
                .json(body),
            operation,
        )
    }

    pub(crate) fn put<T: DeserializeOwned, B: Serialize>(
        &self,
        path: &str,
        body: &B,
        operation: &str,
    ) -> Result<Option<T>, PhasegentError> {
        self.send_optional(
            self.client
                .put(self.endpoint(path)?)
                .header(CONTENT_TYPE, "application/json")
                .json(body),
            operation,
        )
    }

    /// Raw Redmine attachment upload: `POST /uploads.json?filename=<basename>`
    /// with `Content-Type: application/octet-stream` and the file bytes as
    /// the body. Returns the transient upload token on success. The token
    /// never appears in error messages or logs; only the redacted API key
    /// flow is used.
    pub(crate) fn post_upload(
        &self,
        filename: &str,
        bytes: &[u8],
        operation: &str,
    ) -> Result<String, PhasegentError> {
        let endpoint = self.endpoint("uploads.json")?;
        let (status, text) = self.response(
            self.client
                .post(endpoint)
                .query(&[("filename", filename)])
                .header(CONTENT_TYPE, "application/octet-stream")
                .body(bytes.to_vec()),
            operation,
        )?;
        if !status.is_success() {
            return Err(self.http_error(status, &text, operation));
        }
        #[derive(serde::Deserialize)]
        struct UploadResponse {
            upload: UploadInner,
        }
        #[derive(serde::Deserialize)]
        struct UploadInner {
            token: String,
        }
        let decoded: UploadResponse =
            serde_json::from_str(&text).map_err(|error| PhasegentError::Decode {
                operation: operation.to_owned(),
                message: self.redact(&error.to_string()),
            })?;
        let token = decoded.upload.token.trim().to_owned();
        if token.is_empty() || token.chars().any(char::is_control) {
            return Err(PhasegentError::Decode {
                operation: operation.to_owned(),
                message: self.redact("Redmine upload response missing token"),
            });
        }
        Ok(token)
    }

    pub(crate) fn delete<T: DeserializeOwned>(
        &self,
        path: &str,
        operation: &str,
    ) -> Result<Option<T>, PhasegentError> {
        self.send_optional(self.client.delete(self.endpoint(path)?), operation)
    }

    pub(crate) fn issue_url(&self, issue: u64) -> String {
        format!("{}/issues/{issue}", self.api_base.trim_end_matches('/'))
    }

    /// Identify the user bound to this HTTP client's API key via
    /// `/users/current.json`. Used to bind a role-scoped credential to a
    /// concrete Redmine user without logging in.
    ///
    /// Reserved for future credential binding (production bootstrap no
    /// longer calls it); allowed dead in non-test builds.
    #[allow(dead_code)]
    pub(crate) fn current_user(
        &self,
    ) -> Result<crate::providers::redmine::model::RedmineCurrentUser, PhasegentError> {
        let response: RedmineCurrentUserResponse =
            self.get("users/current.json", &[], "user current")?;
        Ok(response.user)
    }

    /// Create a user via the admin REST API (`POST /users.json`). The
    /// caller must hold an administrator key; the response carries the
    /// new user's identity (the API key itself is retrieved with
    /// [`Self::get_user`]). Error bodies are decoded and redacted with
    /// the same `http_error` path as every other Redmine call so the
    /// admin key never appears in the surfaced message.
    ///
    /// Used by admin provisioning.
    #[allow(dead_code)]
    pub(crate) fn create_user(
        &self,
        payload: &RedmineNewUser<'_>,
    ) -> Result<RedmineUser, PhasegentError> {
        let response: RedmineUserResponse = self.post("users.json", payload, "user create")?;
        Ok(response.user)
    }

    /// Read a user by id via the admin REST API
    /// (`GET /users/:id.json`). When the caller holds an administrator
    /// key the response includes that user's `api_key`; non-admin reads
    /// omit it. A missing user surfaces as an `Http` 404 through the
    /// shared `http_error` path.
    ///
    /// Used by admin provisioning.
    #[allow(dead_code)]
    pub(crate) fn get_user(&self, id: u64) -> Result<RedmineUser, PhasegentError> {
        let response: RedmineUserResponse =
            self.get(&format!("users/{id}.json"), &[], "user get")?;
        Ok(response.user)
    }

    /// Create a service user with Redmine-generated credentials
    /// (`POST /users.json` with `generate_password`).
    ///
    /// Provisioning uses this so no password material ever exists in
    /// phasegent memory, logs, or errors: Redmine generates the password
    /// server-side and phasegent only ever handles the returned identity
    /// plus the admin-read API key. The account is created active
    /// (`status=1`), non-admin, with `must_change_passwd` disabled so the
    /// API-key flow never blocks on a password change.
    pub(crate) fn create_service_user(
        &self,
        login: &str,
        firstname: &str,
        lastname: &str,
        mail: &str,
    ) -> Result<RedmineUser, PhasegentError> {
        let payload = RedmineNewUser {
            user: RedmineNewUserFields {
                login,
                firstname,
                lastname,
                mail,
                password: None,
                generate_password: Some(true),
                must_change_passwd: Some(false),
                admin: Some(false),
                status: Some(1),
            },
        };
        let response: RedmineUserResponse = self.post("users.json", &payload, "user create")?;
        Ok(response.user)
    }

    /// List every visible user via the admin REST API
    /// (`GET /users.json`), paginated across all pages with the same
    /// repeated-page and non-advancing-offset safeguards as the other
    /// list helpers. Used by provisioning scans; prefer
    /// [`Self::find_user_by_login`] when only one login is needed.
    pub(crate) fn list_users(&self) -> Result<Vec<RedmineUser>, PhasegentError> {
        self.paginate("user list", |http, offset| {
            let params = [
                ("limit", PAGE_SIZE.to_string()),
                ("offset", offset.to_string()),
            ];
            let page: RedmineUserCollection = http.get("users.json", &params, "user list")?;
            let signature = page
                .users
                .iter()
                .map(|user| user.id.to_string())
                .collect::<Vec<_>>()
                .join(",");
            Ok((page.users, page.total_count, page.limit, signature))
        })
    }

    /// Find one user by exact `login` via the admin REST API.
    ///
    /// Scans `GET /users.json` pages and returns the first record whose
    /// `login` equals `login` exactly. Server-side `name` filtering is
    /// deliberately not relied on so the lookup stays correct even when
    /// the server does fuzzy matching; pagination stops early on a hit
    /// and otherwise terminates with the shared completion rules. A
    /// blank login is a caller error and never issues HTTP. The admin
    /// key is redacted from every error path via the shared helpers.
    pub(crate) fn find_user_by_login(
        &self,
        login: &str,
    ) -> Result<Option<RedmineUser>, PhasegentError> {
        let target = login.trim();
        if target.is_empty() {
            return Err(PhasegentError::config("Redmine user login cannot be empty"));
        }
        let mut offset: usize = 0;
        let mut previous_signature: Option<String> = None;
        let budget = ScanBudget::start();
        for _ in 0..MAX_PAGES {
            let params = [
                ("limit", PAGE_SIZE.to_string()),
                ("offset", offset.to_string()),
            ];
            let page: RedmineUserCollection =
                self.get_with_budget("users.json", &params, "user list", budget)?;
            budget.remaining("user list")?;
            if let Some(found) = page.users.iter().find(|user| user.login == target) {
                return Ok(Some(found.clone()));
            }
            let signature = page
                .users
                .iter()
                .map(|user| user.id.to_string())
                .collect::<Vec<_>>()
                .join(",");
            if previous_signature.as_deref() == Some(signature.as_str()) && !page.users.is_empty() {
                return Err(PhasegentError::pagination(
                    "user list",
                    "Redmine returned the same non-empty page repeatedly",
                ));
            }
            let count = page.users.len();
            let response_limit = page.limit.unwrap_or(PAGE_SIZE).max(1);
            let complete =
                page_is_complete("user list", offset, count, page.total_count, response_limit)?;
            if complete {
                return Ok(None);
            }
            let next_offset = offset.saturating_add(count);
            if next_offset <= offset {
                return Err(PhasegentError::pagination(
                    "user list",
                    "Redmine pagination offset did not advance",
                ));
            }
            offset = next_offset;
            previous_signature = Some(signature);
        }
        Err(PhasegentError::pagination(
            "user list",
            "pagination exceeded the safety limit",
        ))
    }

    /// Ensure the given user holds the role named `role_name` on the project,
    /// adding the membership when missing and adding the role without
    /// dropping any unrelated roles that were already attached. Returns a
    /// `RedmineUserMembershipOutcome` whose `status` is `added`, `updated`,
    /// `existing`, or `warning`. Caller-provided role and user must be
    /// authoritative; the lookup that resolves a role name to its id is the
    /// only step that may surface a warning for an ambiguous or missing role.
    pub(crate) fn ensure_user_membership(
        &self,
        project_id: u64,
        user: &crate::providers::redmine::model::RedmineCurrentUser,
        role_name: &str,
    ) -> Result<RedmineUserMembershipOutcome, PhasegentError> {
        let roles = self.list_roles()?;
        let roles = roles
            .into_iter()
            .filter(|role| role.name == role_name)
            .collect::<Vec<_>>();
        let role = match roles.as_slice() {
            [role] => role.clone(),
            [] => {
                return Ok(user_warning(user, role_name, 0, "role was not found"));
            }
            _ => {
                return Ok(user_warning(user, role_name, 0, "role is ambiguous"));
            }
        };
        let memberships = self.list_memberships(project_id)?;
        let existing = memberships.into_iter().find(|membership| {
            membership
                .user
                .as_ref()
                .is_some_and(|membership_user| membership_user.id == user.id)
        });
        let Some(existing) = existing else {
            let payload = RedmineNewUserMembership {
                membership: RedmineNewUserMembershipFields {
                    user_id: user.id,
                    role_ids: vec![role.id],
                },
            };
            let _: Option<Value> = self.post_optional(
                &format!("projects/{project_id}/memberships.json"),
                &payload,
                "user membership create",
            )?;
            return Ok(RedmineUserMembershipOutcome {
                user_id: user.id,
                user_login: user.login.clone(),
                role_id: role.id,
                role_name: role.name.clone(),
                status: "added".to_owned(),
                warning: None,
            });
        };
        if existing
            .roles
            .iter()
            .any(|candidate| candidate.id == role.id)
        {
            return Ok(RedmineUserMembershipOutcome {
                user_id: user.id,
                user_login: user.login.clone(),
                role_id: role.id,
                role_name: role.name.clone(),
                status: "existing".to_owned(),
                warning: None,
            });
        }
        let mut role_ids = existing
            .roles
            .into_iter()
            .map(|candidate| candidate.id)
            .collect::<Vec<_>>();
        role_ids.push(role.id);
        let payload = RedmineUpdateMembership {
            membership: RedmineUpdateMembershipFields { role_ids },
        };
        let _: Option<Value> = self.put(
            &format!("memberships/{}.json", existing.id),
            &payload,
            "user membership update",
        )?;
        Ok(RedmineUserMembershipOutcome {
            user_id: user.id,
            user_login: user.login.clone(),
            role_id: role.id,
            role_name: role.name.clone(),
            status: "updated".to_owned(),
            warning: None,
        })
    }

    pub(crate) fn list_roles(
        &self,
    ) -> Result<Vec<crate::providers::redmine::model::RedmineRole>, PhasegentError> {
        self.paginate("role list", |http, offset| {
            let params = [
                ("limit", PAGE_SIZE.to_string()),
                ("offset", offset.to_string()),
            ];
            let page: RedmineRoleCollection = http.get("roles.json", &params, "role list")?;
            let signature = page
                .roles
                .iter()
                .map(|role| role.id.to_string())
                .collect::<Vec<_>>()
                .join(",");
            Ok((page.roles, page.total_count, page.limit, signature))
        })
    }

    pub(crate) fn list_memberships(
        &self,
        project_id: u64,
    ) -> Result<Vec<crate::providers::redmine::model::RedmineMembership>, PhasegentError> {
        self.paginate("membership list", |http, offset| {
            let params = [
                ("limit", PAGE_SIZE.to_string()),
                ("offset", offset.to_string()),
            ];
            let page: RedmineMembershipCollection = http.get(
                &format!("projects/{project_id}/memberships.json"),
                &params,
                "membership list",
            )?;
            let signature = page
                .memberships
                .iter()
                .map(|membership| membership.id.to_string())
                .collect::<Vec<_>>()
                .join(",");
            Ok((page.memberships, page.total_count, page.limit, signature))
        })
    }

    pub(crate) fn paginate<T, F>(
        &self,
        operation: &str,
        mut fetch: F,
    ) -> Result<Vec<T>, PhasegentError>
    where
        F: FnMut(
            &RedmineScan<'_>,
            usize,
        ) -> Result<(Vec<T>, Option<usize>, Option<usize>, String), PhasegentError>,
    {
        let mut items = Vec::new();
        let mut offset = 0;
        let mut previous_signature = None;
        let scan = RedmineScan {
            http: self,
            budget: ScanBudget::start(),
        };
        for _ in 0..MAX_PAGES {
            let (page_items, total_count, limit, signature) = fetch(&scan, offset)?;
            scan.budget.remaining(operation)?;
            if previous_signature.as_deref() == Some(signature.as_str()) && !page_items.is_empty() {
                return Err(PhasegentError::pagination(
                    operation,
                    "Redmine returned the same non-empty page repeatedly",
                ));
            }
            let count = page_items.len();
            let response_limit = limit.unwrap_or(PAGE_SIZE).max(1);
            let complete = page_is_complete(operation, offset, count, total_count, response_limit)?;
            items.extend(page_items);
            if complete {
                return Ok(items);
            }
            let next_offset = offset.saturating_add(count);
            if next_offset <= offset {
                return Err(PhasegentError::pagination(
                    operation,
                    "Redmine pagination offset did not advance",
                ));
            }
            offset = next_offset;
            previous_signature = Some(signature);
        }
        Err(PhasegentError::pagination(
            operation,
            "pagination exceeded the safety limit",
        ))
    }

    fn endpoint(&self, path: &str) -> Result<Url, PhasegentError> {
        let mut url = Url::parse(&self.api_base).map_err(|error| {
            PhasegentError::config(format!("invalid Redmine API base URL: {error}"))
        })?;
        let base_path = url.path().trim_end_matches('/');
        let endpoint = path.trim_start_matches('/');
        let full_path = if base_path.is_empty() {
            format!("/{endpoint}")
        } else {
            format!("{base_path}/{endpoint}")
        };
        url.set_path(&full_path);
        url.set_query(None);
        url.set_fragment(None);
        Ok(url)
    }

    fn send<T: DeserializeOwned>(
        &self,
        request: RequestBuilder,
        operation: &str,
    ) -> Result<T, PhasegentError> {
        let (status, text) = self.response(request, operation)?;
        if !status.is_success() {
            return Err(self.http_error(status, &text, operation));
        }
        serde_json::from_str(&text).map_err(|error| PhasegentError::Decode {
            operation: operation.to_owned(),
            message: self.redact(&error.to_string()),
        })
    }

    fn send_optional<T: DeserializeOwned>(
        &self,
        request: RequestBuilder,
        operation: &str,
    ) -> Result<Option<T>, PhasegentError> {
        let (status, text) = self.response(request, operation)?;
        if !status.is_success() {
            return Err(self.http_error(status, &text, operation));
        }
        if status == StatusCode::NO_CONTENT || text.trim().is_empty() {
            return Ok(None);
        }
        serde_json::from_str(&text)
            .map(Some)
            .map_err(|error| PhasegentError::Decode {
                operation: operation.to_owned(),
                message: self.redact(&error.to_string()),
            })
    }

    fn response(
        &self,
        request: RequestBuilder,
        operation: &str,
    ) -> Result<(StatusCode, String), PhasegentError> {
        // Mutation path: no retry.
        let response = request
            .header(ACCEPT, "application/json")
            .header("X-Redmine-API-Key", self.api_key.as_str())
            .send()
            .map_err(|error| PhasegentError::request(operation, self.redact(&error.to_string())))?;
        let status = response.status();
        let text = response
            .text()
            .map_err(|error| PhasegentError::request(operation, self.redact(&error.to_string())))?;
        Ok((status, text))
    }

    fn response_with_retry(
        &self,
        request: RequestBuilder,
        operation: &str,
        budget: ScanBudget,
    ) -> Result<(StatusCode, String), PhasegentError> {
        let (status, _headers, text) = crate::infra::http_client::fetch_with_budget(
            request
                .header(ACCEPT, "application/json")
                .header("X-Redmine-API-Key", self.api_key.as_str()),
            operation,
            |message| self.redact(message),
            budget,
        )?;
        Ok((status, text))
    }

    fn http_error(&self, status: StatusCode, text: &str, operation: &str) -> PhasegentError {
        let message = serde_json::from_str::<RedmineErrorResponse>(text)
            .ok()
            .map(|error| {
                error
                    .errors
                    .into_iter()
                    .map(error_value)
                    .collect::<Vec<_>>()
                    .join("; ")
            })
            .filter(|message| !message.is_empty())
            .unwrap_or_else(|| {
                if text.trim().is_empty() {
                    format!("Redmine {operation} failed with HTTP {}", status.as_u16())
                } else {
                    "Redmine returned an error".to_owned()
                }
            });
        PhasegentError::Http {
            operation: operation.to_owned(),
            status: status.as_u16(),
            message: cap(&self.redact(&message)),
        }
    }

    fn redact(&self, value: &str) -> String {
        if self.api_key.is_empty() {
            value.to_owned()
        } else {
            value.replace(&self.api_key, "[redacted]")
        }
    }
}

fn error_value(value: Value) -> String {
    value
        .as_str()
        .map(str::to_owned)
        .or_else(|| {
            value
                .get("message")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_else(|| value.to_string())
}

fn cap(value: &str) -> String {
    value.chars().take(MAX_ERROR_MESSAGE).collect()
}

/// HTTP client for the companion `redmine_git_mirror` Redmine plugin.
///
/// The plugin runs at the Redmine base URL (no `/api/v1`) and authenticates
/// with an `Authorization: Bearer <key>` header instead of the role-scoped
/// `X-Redmine-API-Key` header. This client keeps that flow fully separate
/// from `RedmineHttp` so neither credential leaks into the other's
/// redaction paths or request signatures.
pub(crate) struct RedmineGitMirrorHttp {
    client: Client,
    base_url: String,
    bearer_key: String,
}

/// Outcome of a single plugin call that distinguishes `404 Not Found`
/// (treated as an optional missing entry) from other non-success responses
/// (propagated as actionable errors).
pub(crate) enum RedmineGitMirrorLookup<T> {
    Found(T),
    Missing,
}

impl RedmineGitMirrorHttp {
    pub(crate) fn new(base_url: String, bearer_key: String) -> Result<Self, PhasegentError> {
        let bearer_key = bearer_key.trim().to_owned();
        if bearer_key.is_empty() {
            return Err(PhasegentError::auth(
                "Redmine git mirror plugin key is empty",
            ));
        }
        let mut parsed = Url::parse(&base_url).map_err(|error| {
            PhasegentError::config(format!("invalid Redmine base URL: {error}"))
        })?;
        if parsed.host_str().is_none() {
            return Err(PhasegentError::config(
                "Redmine git mirror plugin URL must include a host",
            ));
        }
        let trimmed_path = parsed.path().trim_end_matches('/').to_owned();
        let new_path = if trimmed_path.is_empty() {
            "/".to_owned()
        } else {
            trimmed_path
        };
        parsed.set_path(&new_path);
        parsed.set_query(None);
        parsed.set_fragment(None);
        let base_url = parsed.to_string().trim_end_matches('/').to_owned();
        let client = crate::infra::http_client::build_client()
            .map_err(|error| PhasegentError::request("mirror client build", error))?;
        Ok(Self {
            client,
            base_url,
            bearer_key,
        })
    }

    /// Issue a `GET` against the plugin and decode the response. The
    /// companion `redmine_git_mirror` plugin returns `200 OK` when the
    /// mirror exists and `404 Not Found` when it does not; the helper
    /// surfaces the latter as `Missing` so callers can decide whether to
    /// POST.
    pub(crate) fn get<T: DeserializeOwned>(
        &self,
        path: &str,
        operation: &str,
    ) -> Result<RedmineGitMirrorLookup<T>, PhasegentError> {
        let request = self
            .client
            .get(self.endpoint(path)?)
            .header(AUTHORIZATION, format!("Bearer {}", self.bearer_key));
        let (status, text) = self.response_with_retry(request, operation)?;
        if status == StatusCode::NOT_FOUND {
            return Ok(RedmineGitMirrorLookup::Missing);
        }
        if !status.is_success() {
            return Err(self.http_error(status, &text, operation));
        }
        let decoded = serde_json::from_str(&text).map_err(|error| PhasegentError::Decode {
            operation: operation.to_owned(),
            message: self.redact(&error.to_string()),
        })?;
        Ok(RedmineGitMirrorLookup::Found(decoded))
    }

    /// Issue a `POST` against the plugin with a JSON body. Accepts both
    /// `200 OK` (synchronous completion) and `202 Accepted` (queued
    /// asynchronous job) so the bootstrap path treats a freshly queued
    /// mirror as a successful outcome.
    pub(crate) fn post<T: DeserializeOwned, B: Serialize>(
        &self,
        path: &str,
        body: &B,
        operation: &str,
    ) -> Result<T, PhasegentError> {
        let request = self
            .client
            .post(self.endpoint(path)?)
            .header(AUTHORIZATION, format!("Bearer {}", self.bearer_key))
            .header(CONTENT_TYPE, "application/json")
            .json(body);
        let (status, text) = self.response(request, operation)?;
        if status != StatusCode::OK && status != StatusCode::ACCEPTED {
            return Err(self.http_error(status, &text, operation));
        }
        serde_json::from_str(&text).map_err(|error| PhasegentError::Decode {
            operation: operation.to_owned(),
            message: self.redact(&error.to_string()),
        })
    }

    fn endpoint(&self, path: &str) -> Result<Url, PhasegentError> {
        let mut url = Url::parse(&self.base_url).map_err(|error| {
            PhasegentError::config(format!("invalid Redmine base URL: {error}"))
        })?;
        let base_path = url.path().trim_end_matches('/');
        let endpoint = path.trim_start_matches('/');
        let full_path = if base_path.is_empty() {
            format!("/{endpoint}")
        } else {
            format!("{base_path}/{endpoint}")
        };
        url.set_path(&full_path);
        url.set_query(None);
        url.set_fragment(None);
        Ok(url)
    }

    fn response(
        &self,
        request: RequestBuilder,
        operation: &str,
    ) -> Result<(StatusCode, String), PhasegentError> {
        // Mutation POST: no retry.
        let response = request
            .header(ACCEPT, "application/json")
            .send()
            .map_err(|error| PhasegentError::request(operation, self.redact(&error.to_string())))?;
        let status = response.status();
        let text = response
            .text()
            .map_err(|error| PhasegentError::request(operation, self.redact(&error.to_string())))?;
        Ok((status, text))
    }

    fn response_with_retry(
        &self,
        request: RequestBuilder,
        operation: &str,
    ) -> Result<(StatusCode, String), PhasegentError> {
        let (status, _headers, text) = crate::infra::http_client::fetch_with_retry(
            request.header(ACCEPT, "application/json"),
            operation,
            |message| self.redact(message),
        )?;
        Ok((status, text))
    }

    fn http_error(&self, status: StatusCode, text: &str, operation: &str) -> PhasegentError {
        let message = serde_json::from_str::<RedmineErrorResponse>(text)
            .ok()
            .map(|error| {
                error
                    .errors
                    .into_iter()
                    .map(error_value)
                    .collect::<Vec<_>>()
                    .join("; ")
            })
            .filter(|message| !message.is_empty())
            .unwrap_or_else(|| {
                if text.trim().is_empty() {
                    format!(
                        "Redmine git mirror {operation} failed with HTTP {}",
                        status.as_u16()
                    )
                } else {
                    "Redmine git mirror plugin returned an error".to_owned()
                }
            });
        PhasegentError::Http {
            operation: operation.to_owned(),
            status: status.as_u16(),
            message: cap(&self.redact(&message)),
        }
    }

    fn redact(&self, value: &str) -> String {
        if self.bearer_key.is_empty() {
            value.to_owned()
        } else {
            value.replace(&self.bearer_key, "[redacted]")
        }
    }
}

fn user_warning(
    user: &crate::providers::redmine::model::RedmineCurrentUser,
    role_name: &str,
    role_id: u64,
    detail: &str,
) -> RedmineUserMembershipOutcome {
    let login = if user.login.is_empty() {
        format!("#{}", user.id)
    } else {
        user.login.clone()
    };
    let warning = format!("Redmine {detail}: user '{login}', role '{role_name}'");
    RedmineUserMembershipOutcome {
        user_id: user.id,
        user_login: login,
        role_id,
        role_name: role_name.to_owned(),
        status: "warning".to_owned(),
        warning: Some(warning),
    }
}
