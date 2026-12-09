use core::ffi::{c_void, CStr};
use esp_idf_sys as sys;
use std::ffi::CString;

pub const DEFAULT_TIMEOUT_MS: u32 = 8000;
pub const DEFAULT_MAX_BODY_BYTES: usize = 1024 * 1024;
pub const DEFAULT_MAX_REDIRECTS: u8 = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HttpMethod {
    Get,
    Head,
    Post,
    Put,
    Delete,
}

impl HttpMethod {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_uppercase().as_str() {
            "GET" => Some(Self::Get),
            "HEAD" => Some(Self::Head),
            "POST" => Some(Self::Post),
            "PUT" => Some(Self::Put),
            "DELETE" => Some(Self::Delete),
            _ => None,
        }
    }

    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Get),
            1 => Some(Self::Head),
            2 => Some(Self::Post),
            3 => Some(Self::Put),
            4 => Some(Self::Delete),
            _ => None,
        }
    }

    #[allow(dead_code)]
    pub fn as_u8(self) -> u8 {
        match self {
            Self::Get => 0,
            Self::Head => 1,
            Self::Post => 2,
            Self::Put => 3,
            Self::Delete => 4,
        }
    }

    fn to_idf(self) -> sys::esp_http_client_method_t {
        match self {
            Self::Get => sys::esp_http_client_method_t_HTTP_METHOD_GET,
            Self::Head => sys::esp_http_client_method_t_HTTP_METHOD_HEAD,
            Self::Post => sys::esp_http_client_method_t_HTTP_METHOD_POST,
            Self::Put => sys::esp_http_client_method_t_HTTP_METHOD_PUT,
            Self::Delete => sys::esp_http_client_method_t_HTTP_METHOD_DELETE,
        }
    }
}

pub struct HttpRequest<'a> {
    pub url: &'a str,
    pub method: HttpMethod,
    pub headers: &'a [(&'a str, &'a str)],
    pub body: &'a [u8],
    pub follow_redirects: bool,
    pub max_redirects: u8,
    pub timeout_ms: u32,
    pub max_body_bytes: usize,
    pub insecure: bool,
}

impl<'a> HttpRequest<'a> {
    pub fn get(url: &'a str) -> Self {
        Self {
            url,
            method: HttpMethod::Get,
            headers: &[],
            body: &[],
            follow_redirects: true,
            max_redirects: DEFAULT_MAX_REDIRECTS,
            timeout_ms: DEFAULT_TIMEOUT_MS,
            max_body_bytes: DEFAULT_MAX_BODY_BYTES,
            insecure: false,
        }
    }
}

pub struct HttpResponse {
    pub status: u16,
    pub final_url: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpResponse {
    #[allow(dead_code)]
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    #[allow(dead_code)]
    pub fn content_type(&self) -> Option<&str> {
        self.header("content-type")
    }
}

struct EventState {
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    max_body_bytes: usize,
    follow_redirects: bool,
}

unsafe extern "C" fn http_event_handler(evt: *mut sys::esp_http_client_event_t) -> sys::esp_err_t {
    if evt.is_null() {
        return sys::ESP_OK;
    }
    let e = &*evt;
    if e.user_data.is_null() {
        return sys::ESP_OK;
    }
    let state = &mut *(e.user_data as *mut EventState);
    match e.event_id {
        sys::esp_http_client_event_id_t_HTTP_EVENT_REDIRECT => {
            // Only discard the redirect response when the client will follow it;
            // otherwise keep status/headers (e.g. `Location`) for the caller.
            if state.follow_redirects {
                state.headers.clear();
                state.body.clear();
            }
        }
        sys::esp_http_client_event_id_t_HTTP_EVENT_ON_HEADER => {
            if state.headers.len() < 64 && !e.header_key.is_null() && !e.header_value.is_null() {
                let k = CStr::from_ptr(e.header_key).to_string_lossy().into_owned();
                let v = CStr::from_ptr(e.header_value)
                    .to_string_lossy()
                    .into_owned();
                state.headers.push((k, v));
            }
        }
        sys::esp_http_client_event_id_t_HTTP_EVENT_ON_DATA => {
            if !e.data.is_null() && e.data_len > 0 && state.body.len() < state.max_body_bytes {
                let avail = state.max_body_bytes - state.body.len();
                let take = (e.data_len as usize).min(avail);
                let slice = core::slice::from_raw_parts(e.data as *const u8, take);
                state.body.extend_from_slice(slice);
            }
        }
        _ => {}
    }
    sys::ESP_OK
}

pub fn normalize_url(raw: &str) -> String {
    let t = raw.trim();
    if t.starts_with("http://") || t.starts_with("https://") {
        t.to_string()
    } else {
        format!("http://{}", t)
    }
}

pub fn execute(req: &HttpRequest<'_>) -> Result<HttpResponse, String> {
    let norm_url = normalize_url(req.url);
    let c_url = CString::new(norm_url.as_str()).map_err(|_| String::from("invalid URL"))?;
    let c_ua = CString::new("Cyberdeck/0.2").unwrap();

    let mut state = EventState {
        headers: Vec::new(),
        body: Vec::new(),
        max_body_bytes: req.max_body_bytes.max(1024),
        follow_redirects: req.follow_redirects,
    };

    unsafe {
        let mut cfg: sys::esp_http_client_config_t = core::mem::zeroed();
        cfg.url = c_url.as_ptr();
        cfg.user_agent = c_ua.as_ptr();
        cfg.method = req.method.to_idf();
        cfg.timeout_ms = req.timeout_ms.max(500) as core::ffi::c_int;
        cfg.disable_auto_redirect = !req.follow_redirects;
        cfg.max_redirection_count = req.max_redirects as core::ffi::c_int;
        cfg.buffer_size = 2048;
        cfg.buffer_size_tx = 1024;
        cfg.event_handler = Some(http_event_handler);
        cfg.user_data = &mut state as *mut EventState as *mut c_void;
        if !req.insecure {
            cfg.crt_bundle_attach = Some(sys::esp_crt_bundle_attach);
        }

        let client = sys::esp_http_client_init(&cfg);
        if client.is_null() {
            return Err(String::from("http init failed"));
        }

        // Keep CStrings alive for the duration of `esp_http_client_set_header` / `perform`.
        let mut header_cstrs = Vec::with_capacity(req.headers.len());
        for &(k, v) in req.headers {
            if let (Ok(ck), Ok(cv)) = (CString::new(k), CString::new(v)) {
                let _ = sys::esp_http_client_set_header(client, ck.as_ptr(), cv.as_ptr());
                header_cstrs.push((ck, cv));
            }
        }

        if !req.body.is_empty() {
            let _ = sys::esp_http_client_set_post_field(
                client,
                req.body.as_ptr() as *const core::ffi::c_char,
                req.body.len() as core::ffi::c_int,
            );
        }

        let err = sys::esp_http_client_perform(client);
        if err != sys::ESP_OK {
            let name = CStr::from_ptr(sys::esp_err_to_name(err))
                .to_string_lossy()
                .into_owned();
            sys::esp_http_client_cleanup(client);
            return Err(format!("http error: {} ({})", name, err));
        }

        let status = sys::esp_http_client_get_status_code(client).clamp(0, 999) as u16;
        let mut url_buf = [0u8; 512];
        let final_url = if sys::esp_http_client_get_url(
            client,
            url_buf.as_mut_ptr() as *mut core::ffi::c_char,
            url_buf.len() as core::ffi::c_int,
        ) == sys::ESP_OK
        {
            CStr::from_ptr(url_buf.as_ptr() as *const core::ffi::c_char)
                .to_string_lossy()
                .into_owned()
        } else {
            norm_url
        };

        sys::esp_http_client_cleanup(client);

        Ok(HttpResponse {
            status,
            final_url,
            headers: state.headers,
            body: state.body,
        })
    }
}
