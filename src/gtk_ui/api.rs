use std::collections::HashSet;

use hbb_common::tokio;
use serde_json::Value;
use url::form_urlencoded;

use super::{
    account::{api_request, HttpResponse},
    tr,
};

const PAGE_SIZE: usize = 100;

#[derive(Debug)]
pub(crate) enum ApiError {
    /// HTTP 401: the token is no longer valid.
    Unauthorized,
    /// HTTP 404: the server does not provide this API.
    NotFound,
    Other(String),
}

impl ApiError {
    pub(crate) fn message(&self) -> String {
        match self {
            ApiError::Unauthorized => "HTTP 401".to_owned(),
            ApiError::NotFound => "HTTP 404".to_owned(),
            ApiError::Other(s) => s.clone(),
        }
    }
}

pub(crate) fn query_string(params: &[(&str, &str)]) -> String {
    let mut ser = form_urlencoded::Serializer::new(String::new());
    for (k, v) in params {
        ser.append_pair(k, v);
    }
    ser.finish()
}

pub(crate) fn request(
    method: &str,
    path: &str,
    body: Option<String>,
) -> Result<HttpResponse, ApiError> {
    // An explicit empty body makes reqwest send `Content-Length: 0`, which the
    // server expects on these POSTs.
    let body = body.or_else(|| (method != "GET").then(String::new));
    let resp = api_request(method, path, body, true).map_err(|e| ApiError::Other(e.to_string()))?;
    match resp.status {
        401 => Err(ApiError::Unauthorized),
        404 => Err(ApiError::NotFound),
        _ => Ok(resp),
    }
}

fn short_body_error(resp: &HttpResponse, err: impl ToString) -> String {
    let detail = if !resp.body.is_empty() && resp.body.len() < 128 {
        resp.body.clone()
    } else {
        err.to_string()
    };
    if resp.status != 200 {
        format!("HTTP {}, {detail}", resp.status)
    } else {
        detail
    }
}

/// Decodes a JSON response, turning `{"error": ...}` and non-200 statuses into errors.
pub(crate) fn json_response(resp: &HttpResponse) -> Result<Value, ApiError> {
    let v: Value =
        serde_json::from_str(&resp.body).map_err(|e| ApiError::Other(short_body_error(resp, e)))?;
    if let Some(err) = v.get("error") {
        return Err(ApiError::Other(
            err.as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| err.to_string()),
        ));
    }
    if resp.status != 200 {
        return Err(ApiError::Other(format!("HTTP {}", resp.status)));
    }
    Ok(v)
}

/// Result of an add/update/delete call, which returns an empty body on success.
pub(crate) fn action(method: &str, path: &str, body: String) -> Result<(), String> {
    let resp = match request(method, path, Some(body)) {
        Ok(r) => r,
        Err(ApiError::Unauthorized) => {
            glib_handle_unauthorized();
            return Err(ApiError::Unauthorized.message());
        }
        Err(e) => return Err(e.message()),
    };
    if resp.status == 200 && resp.body.trim().is_empty() {
        return Ok(());
    }
    let parsed: Option<Value> = serde_json::from_str(&resp.body).ok();
    if let Some(err) = parsed.as_ref().and_then(|v| v.get("error")) {
        return Err(err
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| err.to_string()));
    }
    if resp.status == 200 {
        return Ok(());
    }
    let mut msg = format!("HTTP {}", resp.status);
    if !resp.body.is_empty() {
        msg += ", ";
        msg += &resp.body;
    }
    Err(msg)
}

/// Collects every page of a `{total, data: [...]}` listing.
pub(crate) fn paged(
    method: &str,
    path: &str,
    params: &[(&str, &str)],
) -> Result<Vec<Value>, ApiError> {
    let mut out = Vec::new();
    let mut current = 0usize;
    let mut total = 0usize;
    loop {
        current += 1;
        let page = current.to_string();
        let size = PAGE_SIZE.to_string();
        let mut all = vec![("current", page.as_str()), ("pageSize", size.as_str())];
        all.extend_from_slice(params);
        let resp = request(method, &format!("{path}?{}", query_string(&all)), None)?;
        let v = json_response(&resp)?;
        if total == 0 {
            total = v["total"].as_u64().unwrap_or(0) as usize;
        }
        if let Some(data) = v["data"].as_array() {
            out.extend(data.iter().cloned());
        }
        if current * PAGE_SIZE >= total {
            break;
        }
    }
    Ok(out)
}

/// Converts an API error to the text shown in a tab, logging out on 401.
pub(crate) fn pull_error(tip: &str, err: &ApiError) -> String {
    if matches!(err, ApiError::Unauthorized) {
        glib_handle_unauthorized();
    }
    format!("{}: {}", tr(tip), tr(&err.message()))
}

/// Defers the logout to the GTK thread, since callers may run on a worker thread.
fn glib_handle_unauthorized() {
    gtk::glib::MainContext::default().invoke(super::account::handle_unauthorized);
}

/// Asks the rendezvous server which of `ids` are online right now.
#[tokio::main(flavor = "current_thread")]
pub(crate) async fn query_onlines(ids: Vec<String>) -> HashSet<String> {
    let mut onlines = HashSet::new();
    if ids.is_empty() {
        return onlines;
    }
    crate::client::peer_online::query_online_states(ids, |on, _| {
        onlines = on.into_iter().collect();
    })
    .await;
    onlines
}

pub(crate) fn str_field(v: &Value, key: &str) -> String {
    match &v[key] {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_string_encodes_values() {
        assert_eq!(
            query_string(&[("ab", "a b&c"), ("pageSize", "100")]),
            "ab=a+b%26c&pageSize=100"
        );
    }
}
