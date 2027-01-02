use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use serde_json::{Map, Value, json};

use crate::extensions::inference::provider_session::{
    ProviderSessionError, RoutedToolDefinition,
};
use crate::runner::box_tool_access::{
    RunnerBoxReadRequest, RunnerBoxResourcePort, RunnerBoxShellRequest,
    RunnerBoxWriteRequest,
};
use crate::runner::routed_provider_runtime::RoutedToolBridge;
use crate::runner::sand_action_audit::{
    navigation_probe_command, normalize_navigation_url, parse_navigation_probe_output,
};
use crate::runner::sand_browser_auto_review::SandBrowserReviewState;
use crate::runner::sand_computer_auto_review::SAND_COMPUTER_PAGE_STATE_CHROME_UNREACHABLE;
use crate::media_mime::detect_supported_image_mime_type;

use super::sand_browser_driver_source::{
    SAND_BROWSER_DRIVER_BOX_DIR, SAND_BROWSER_DRIVER_BOX_PATH,
    SAND_BROWSER_DRIVER_SOURCE, SAND_BROWSER_RESULT_MARKER,
};

pub const BOX_CDP_PORT_BASE: u32 = 9_222;
pub const PENDING_SCREENSHOT_CAP: usize = 32;

pub fn browser_image_mime_type(bytes: &[u8], path: &str) -> Option<&'static str> {
    if bytes.len() >= 12
        && &bytes[4..8] == b"ftyp"
        && bytes[8..12].windows(4).any(|brand| brand == b"avif")
    {
        return Some("image/avif");
    }
    if let Some(mime) = detect_supported_image_mime_type(bytes) {
        return matches!(
            mime,
            "image/avif" | "image/gif" | "image/jpeg" | "image/png" | "image/webp"
        )
        .then_some(mime);
    }
    (bytes.len() < 8).then(|| match path.rsplit('.').next()?.to_ascii_lowercase().as_str() {
        "avif" => Some("image/avif"),
        "gif" => Some("image/gif"),
        "jpeg" | "jpg" => Some("image/jpeg"),
        "png" => Some("image/png"),
        "webp" => Some("image/webp"),
        _ => None,
    })?
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserEnvelope {
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image_key: Option<String>,
}



#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserDriverResponse {
    pub ok: bool,
    pub error: Option<String>,
    pub summary: Option<String>,
    pub data: Option<String>,
    pub url: Option<String>,
    pub title: Option<String>,
    pub view_id: Option<String>,
    pub generation: Option<String>,
    pub frame_name: Option<String>,
    pub frame_url: Option<String>,
    pub screenshot: Option<bool>,
}

pub fn to_driver_response(parsed: &Map<String, Value>) -> BrowserDriverResponse {
    BrowserDriverResponse {
        ok: parsed.get("ok").and_then(Value::as_bool).unwrap_or(false),
        error: string_field(parsed, "error"),
        summary: string_field(parsed, "summary"),
        data: string_field(parsed, "data"),
        url: string_field(parsed, "url"),
        title: string_field(parsed, "title"),
        view_id: string_field(parsed, "viewId"),
        generation: string_field(parsed, "generation"),
        frame_name: string_field(parsed, "frameName"),
        frame_url: string_field(parsed, "frameUrl"),
        screenshot: parsed.get("screenshot").and_then(Value::as_bool),
    }
}

pub fn parse_driver_response(stdout: &str) -> Option<BrowserDriverResponse> {
    for line in stdout.lines().rev() {
        let Some(marker_index) = line.find(SAND_BROWSER_RESULT_MARKER) else {
            continue;
        };
        let raw = &line[marker_index + SAND_BROWSER_RESULT_MARKER.len()..];
        let parsed: Value = serde_json::from_str(raw).ok()?;
        let object = parsed.as_object()?;
        return Some(to_driver_response(object));
    }
    None
}

fn read_browser_review_text(
    box_resources: &dyn RunnerBoxResourcePort,
    path: &str,
    tool_call_id: &str,
) -> Result<Option<String>, ProviderSessionError> {
    let result = box_resources.execute_read(RunnerBoxReadRequest {
        path: path.to_string(),
        tool_call_id: tool_call_id.to_string(),
        offset: None,
        limit: None,
        encoding_hint: Some("utf8".into()),
    })?;
    match result.get("kind").and_then(Value::as_str) {
        Some("success") => Ok(result
            .pointer("/output/content")
            .and_then(Value::as_str)
            .map(str::to_string)),
        Some("fileNotFound") => Ok(None),
        Some(kind) => Err(ProviderSessionError::Tool(format!(
            "Browser Auto-review could not read {path} ({kind})"
        ))),
        None => Err(ProviderSessionError::Tool(format!(
            "Browser Auto-review received an invalid read response for {path}"
        ))),
    }
}

fn resolve_browser_target_page_url(
    probe_stdout: &str,
    state_json: &str,
    view_id: &str,
) -> Option<String> {
    let parsed = serde_json::from_str::<Value>(state_json).ok();
    let views = parsed
        .as_ref()
        .and_then(|value| value.get("views"))
        .and_then(Value::as_object);
    let urls = parsed
        .as_ref()
        .and_then(|value| value.get("urls"))
        .and_then(Value::as_object);
    if let Some(target_id) = views
        .and_then(|views| views.get(view_id))
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
    {
        if let Some(url) = parse_navigation_probe_output(probe_stdout)
            .iter()
            .find(|target| {
                target.get("type").and_then(Value::as_str) == Some("page")
                    && target.get("id").and_then(Value::as_str) == Some(target_id)
            })
            .and_then(|target| target.get("url"))
            .and_then(Value::as_str)
            .and_then(normalize_navigation_url)
        {
            return Some(url);
        }
    }
    urls.and_then(|urls| urls.get(view_id))
        .and_then(Value::as_str)
        .and_then(normalize_navigation_url)
}


pub fn sanitize_for_box_path(value: &str) -> String {
    let cleaned = value
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-'))
        .take(48)
        .collect::<String>();
    if !cleaned.is_empty() {
        return cleaned;
    }
    format!("call-{}", now_ms())
}

fn screenshot_cache() -> &'static Mutex<VecDeque<(String, String)>> {
    static CACHE: OnceLock<Mutex<VecDeque<(String, String)>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(VecDeque::new()))
}



#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserReviewAction {
    pub op: String,
    pub view_id: String,
    pub url: Option<String>,
    pub r#ref: Option<String>,
    pub element: Option<String>,
    pub text: Option<String>,
    pub value: Option<String>,
    pub values: Option<Vec<String>>,
    pub key: Option<String>,
    pub cdp_method: Option<String>,
    pub cdp_params: Option<String>,
    pub tabs_action: Option<String>,
    pub tab_index: Option<f64>,
    pub x: Option<f64>,
    pub y: Option<f64>,
    pub source_ref: Option<String>,
    pub target_ref: Option<String>,
    pub target_x: Option<f64>,
    pub target_y: Option<f64>,
    pub new_tab: Option<bool>,
    pub submit: Option<bool>,
    pub clear: Option<bool>,
    pub double_click: Option<bool>,
    pub button: Option<String>,
    pub modifiers: Option<Vec<String>>,
    pub file_path: Option<String>,
}


#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserToolSchema {
    pub required: Vec<&'static str>,
    pub enum_values: BTreeMap<&'static str, Vec<&'static str>>,
}

impl Default for BrowserToolSchema {
    fn default() -> Self {
        Self {
            required: Vec::new(),
            enum_values: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserToolSpec {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub op: &'static str,
    pub schema: BrowserToolSchema,
    pub can_navigate: bool,
    pub skip_screenshot: bool,
}

pub fn browser_tool_specs() -> Vec<BrowserToolSpec> {
    vec![
        spec("BROWSER_NAVIGATE", "browser_navigate", "navigate", "Navigate the box browser to a URL. By default reuses your tab; set newTab: true to open in a new tab. Returns the resulting page state with a screenshot.", &["url"], &[], true, false),
        spec("BROWSER_REFRESH", "browser_refresh", "refresh", "Refresh the exact claimed browser tab. Requires the current expectedGeneration and returns a new generation after navigation.", &[], &[], true, false),
        spec("BROWSER_BACK", "browser_back", "back", "Navigate the exact claimed browser tab backward in history. Requires the current expectedGeneration and returns a new generation.", &[], &[], true, false),
        spec("BROWSER_FORWARD", "browser_forward", "forward", "Navigate the exact claimed browser tab forward in history. Requires the current expectedGeneration and returns a new generation.", &[], &[], true, false),
        spec("BROWSER_SNAPSHOT", "browser_snapshot", "snapshot", "Capture a structured snapshot of the current page with ref handles for interactive elements.", &[], &[], false, false),
        spec("BROWSER_CLICK", "browser_click", "click", "Click an element by ref from browser_snapshot.", &["ref"], &[], true, false),
        spec("BROWSER_MOUSE_CLICK_XY", "browser_mouse_click_xy", "mouse_click_xy", "Click at viewport coordinates.", &["x","y"], &[], true, false),
        spec("BROWSER_DOWNLOAD", "browser_download", "download", "Click an element and track the resulting download into the authorized workspace download area with bounded size and SHA-256 evidence.", &["ref"], &[], true, false),
        spec("BROWSER_UPLOAD_FILE", "browser_upload_file", "upload_file", "Upload one explicitly authorized regular file from the box /workspace root into a file input.", &["ref","filePath"], &[], false, false),
        spec("BROWSER_TYPE", "browser_type", "type", "Type text into an editable element by ref.", &["ref","text"], &[], true, false),
        spec("BROWSER_FILL", "browser_fill", "fill", "Set the value of an editable element by ref.", &["ref","value"], &[], false, false),
        spec("BROWSER_SELECT_OPTION", "browser_select_option", "select_option", "Select one or more options in a select element by ref.", &["ref","values"], &[], false, false),
        spec("BROWSER_PRESS_KEY", "browser_press_key", "press_key", "Press a key in the browser page.", &["key"], &[], true, false),
        spec("BROWSER_SCROLL", "browser_scroll", "scroll", "Scroll the page or scroll an element into view.", &[], &[], false, false),
        spec("BROWSER_DRAG", "browser_drag", "drag", "Drag an element by ref to another ref or viewport coordinates.", &["sourceRef"], &[], false, false),
        spec("BROWSER_GET_BOUNDING_BOX", "browser_get_bounding_box", "get_bounding_box", "Get the viewport bounding box for an element ref.", &["ref"], &[], false, true),
        spec("BROWSER_HIGHLIGHT", "browser_highlight", "highlight", "Highlight an element by ref for visual grounding.", &["ref"], &[], false, false),
        spec("BROWSER_CDP", "browser_cdp", "cdp", "Send a Chrome DevTools Protocol command to the target browser tab.", &["method"], &[], true, false),
        spec("BROWSER_TABS", "browser_tabs", "tabs", "List, create, close, or select a browser tab.", &["action"], &[("action", &["list","new","close","select"])], false, true),
        spec("BROWSER_TAKE_SCREENSHOT", "browser_take_screenshot", "screenshot", "Take a screenshot of the current page.", &[], &[], false, false),
    ]
}

pub fn validate_browser_arguments(
    schema: &BrowserToolSchema,
    args: &Map<String, Value>,
) -> Result<(), BrowserDriverError> {
    for key in &schema.required {
        if args.get(*key).is_none_or(|value| value.is_null() || value.as_str() == Some("")) {
            return Err(BrowserDriverError::new(format!("{key} is required")));
        }
    }
    if let Some(value) = args.get("filePath") {
        let path = value.as_str().ok_or_else(|| {
            BrowserDriverError::new("filePath must be a non-empty string")
        })?;
        if path.is_empty() || path.len() > 4096 || path.chars().any(char::is_control) {
            return Err(BrowserDriverError::new(
                "filePath must be a non-empty string of at most 4096 non-control characters",
            ));
        }
    }
    for key in ["frameName", "frameUrl"] {
        if let Some(value) = args.get(key) {
            let value = value.as_str().ok_or_else(|| {
                BrowserDriverError::new(format!("{key} must be a non-empty string"))
            })?;
            if value.is_empty() || value.chars().any(char::is_control) {
                return Err(BrowserDriverError::new(format!(
                    "{key} must be a non-empty string without control characters"
                )));
            }
            if (key == "frameName" && value.len() > 240)
                || (key == "frameUrl" && value.len() > 2048)
            {
                return Err(BrowserDriverError::new(format!("{key} is too long")));
            }
        }
    }
    if let Some(value) = args.get("expectedGeneration") {
        let generation = value.as_str().ok_or_else(|| {
            BrowserDriverError::new("expectedGeneration must be a non-empty string")
        })?;
        if generation.is_empty() || generation.len() > 240 || generation.chars().any(char::is_control) {
            return Err(BrowserDriverError::new(
                "expectedGeneration must be a non-empty string of at most 240 non-control characters",
            ));
        }
    }
    for (key, values) in &schema.enum_values {
        let value = args
            .get(*key)
            .and_then(Value::as_str)
            .ok_or_else(|| BrowserDriverError::new(format!(
                "{key} must be one of {}",
                values.join(", ")
            )))?;
        if !values.contains(&value) {
            return Err(BrowserDriverError::new(format!(
                "{key} must be one of {}",
                values.join(", ")
            )));
        }
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserDriverInvocation {
    pub request: Value,
    pub screenshot_path: Option<String>,
    pub encoded_request: String,
    pub shell_command: String,
}

pub fn build_browser_driver_invocation(
    window_index: u32,
    default_view_id: &str,
    op: &str,
    tool_call_id: &str,
    args: &Map<String, Value>,
    skip_screenshot: bool,
) -> BrowserDriverInvocation {
    let screenshot_path = if skip_screenshot {
        None
    } else {
        Some(format!(
            "{SAND_BROWSER_DRIVER_BOX_DIR}/shot-{}.png",
            sanitize_for_box_path(tool_call_id)
        ))
    };
    let requested_view_id = string_ref(args, "viewId")
        .filter(|value| !value.is_empty())
        .unwrap_or(default_view_id);
    let mut request = args.clone();
    request.insert("op".into(), Value::String(op.to_string()));
    request.insert("display".into(), Value::from(window_index));
    request.insert(
        "cdpPort".into(),
        Value::from(BOX_CDP_PORT_BASE.saturating_add(window_index)),
    );
    request.insert("viewId".into(), Value::String(requested_view_id.to_string()));
    if let Some(path) = screenshot_path.as_deref() {
        request.insert("screenshotPath".into(), Value::String(path.to_string()));
    }
    let request = Value::Object(request);
    let encoded_request = base64::engine::general_purpose::STANDARD
        .encode(request.to_string().as_bytes());
    let shell_command = format!(
        "node {SAND_BROWSER_DRIVER_BOX_PATH} {encoded_request}"
    );
    BrowserDriverInvocation {
        request,
        screenshot_path,
        encoded_request,
        shell_command,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserDriverOutput {
    pub text: String,
    pub image_b64: Option<String>,
    pub is_error: bool,
    pub view_id: Option<String>,
    pub generation: Option<String>,
    pub frame_name: Option<String>,
    pub frame_url: Option<String>,
}

pub fn render_driver_response(
    response: &BrowserDriverResponse,
    image_b64: Option<String>,
) -> BrowserDriverOutput {
    if !response.ok {
        return BrowserDriverOutput {
            text: response
                .error
                .clone()
                .unwrap_or_else(|| "The browser action failed.".into()),
            image_b64: None,
            is_error: true,
            view_id: response.view_id.clone(),
            generation: response.generation.clone(),
            frame_name: response.frame_name.clone(),
            frame_url: response.frame_url.clone(),
        };
    }
    let mut parts = vec![response.summary.clone().unwrap_or_else(|| "Done.".into())];
    if let Some(url) = response.url.as_deref().filter(|url| !url.is_empty()) {
        parts.push(format!(
            "Current page: {} ({url})",
            response.title.as_deref().unwrap_or_default()
        ));
    }
    if let Some(data) = response.data.as_deref().filter(|data| !data.is_empty()) {
        parts.push(data.to_string());
    }
    BrowserDriverOutput {
        text: parts.join("\n\n"),
        image_b64: if response.screenshot == Some(true) {
            image_b64
        } else {
            None
        },
        is_error: false,
        view_id: response.view_id.clone(),
        generation: response.generation.clone(),
        frame_name: response.frame_name.clone(),
        frame_url: response.frame_url.clone(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct BrowserDriverError {
    pub message: String,
}

impl BrowserDriverError {
    pub fn new(message: impl Into<String>) -> Self {
        Self { message: message.into() }
    }
}

pub type BrowserAutoReviewCallback = Arc<
    dyn Fn(&BrowserToolSpec, &Map<String, Value>, &str) -> Result<(), ProviderSessionError>
        + Send
        + Sync,
>;
pub type BrowserPersistImageCallback = Arc<dyn Fn(&[u8], &str) + Send + Sync>;
pub type BrowserPossibleNavigationCallback =
    Arc<dyn Fn(&BrowserDriverResponse) + Send + Sync>;
/// Host-owned pre-execution barrier for Browser's internal box shell calls.
///
/// Frozen Grok routes these calls through HostShellExecutor, which asserts
/// there is no pending approval and records the shell action before delegating
/// to the generated shell resource with skipApproval. Keep that safety/audit
/// boundary here without turning Browser's private driver commands into a
/// second user-facing approval flow.
pub type BrowserShellSafetyCallback = Arc<
    dyn Fn(&RunnerBoxShellRequest) -> Result<(), ProviderSessionError> + Send + Sync,
>;

#[derive(Clone)]
pub struct ProductionBrowserToolExecutor {
    box_resources: Arc<dyn RunnerBoxResourcePort>,
    default_view_id: String,
    auto_review: Option<BrowserAutoReviewCallback>,
    persist_image: Option<BrowserPersistImageCallback>,
    on_possible_navigation: Option<BrowserPossibleNavigationCallback>,
    shell_safety: Option<BrowserShellSafetyCallback>,
}

impl ProductionBrowserToolExecutor {
    pub fn new(
        box_resources: Arc<dyn RunnerBoxResourcePort>,
        default_view_id: impl Into<String>,
    ) -> Self {
        Self {
            box_resources,
            default_view_id: default_view_id.into(),
            auto_review: None,
            persist_image: None,
            on_possible_navigation: None,
            shell_safety: None,
        }
    }





    fn execute_shell(
        &self,
        request: RunnerBoxShellRequest,
    ) -> Result<Value, ProviderSessionError> {
        if let Some(safety) = self.shell_safety.as_ref() {
            safety(&request)?;
        }
        self.box_resources.execute_shell(request)
    }

    fn ensure_driver_uploaded(&self, tool_call_id: &str) -> Result<(), ProviderSessionError> {
        self.ensure_shell_success(
            self.execute_shell(RunnerBoxShellRequest {
                command: format!("mkdir -p {SAND_BROWSER_DRIVER_BOX_DIR} && chmod 700 {SAND_BROWSER_DRIVER_BOX_DIR}"),
                working_directory: "/workspace".into(),
                tool_call_id: format!("{tool_call_id}:browser-driver-dir"),
                is_background: false,
                block_until_ms: None,
            })?,
            "prepare browser driver directory",
        )?;
        self.box_resources.execute_write(RunnerBoxWriteRequest {
            path: SAND_BROWSER_DRIVER_BOX_PATH.into(),
            data: SAND_BROWSER_DRIVER_SOURCE.as_bytes().to_vec(),
            tool_call_id: format!("{tool_call_id}:browser-driver-upload"),
        })
    }

    fn ensure_shell_success(
        &self,
        result: Value,
        operation: &str,
    ) -> Result<(), ProviderSessionError> {
        if result.get("kind").and_then(Value::as_str) != Some("success") {
            return Err(ProviderSessionError::Tool(format!(
                "Could not {operation}: {result}"
            )));
        }
        if result
            .get("exitCode")
            .and_then(Value::as_i64)
            .is_some_and(|code| code != 0)
        {
            return Err(ProviderSessionError::Tool(format!(
                "Could not {operation}: shell exited non-zero ({result})"
            )));
        }
        Ok(())
    }

    fn read_text_file(
        &self,
        path: &str,
        tool_call_id: &str,
    ) -> Result<String, ProviderSessionError> {
        let result = self.box_resources.execute_read(RunnerBoxReadRequest {
            path: path.into(),
            tool_call_id: tool_call_id.into(),
            offset: None,
            limit: None,
            encoding_hint: Some("utf-8".into()),
        })?;
        if result.get("kind").and_then(Value::as_str) != Some("success") {
            return Err(ProviderSessionError::Tool(format!(
                "Browser driver result could not be read: {result}"
            )));
        }
        result
            .pointer("/output/content")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| ProviderSessionError::Tool(
                "Browser driver result file was not textual".into(),
            ))
    }

    fn read_binary_file(
        &self,
        path: &str,
        tool_call_id: &str,
    ) -> Result<Option<Vec<u8>>, ProviderSessionError> {
        let result = self.box_resources.execute_read(RunnerBoxReadRequest {
            path: path.into(),
            tool_call_id: tool_call_id.into(),
            offset: None,
            limit: None,
            encoding_hint: None,
        })?;
        if result.get("kind").and_then(Value::as_str) != Some("success") {
            return Ok(None);
        }
        if let Some(values) = result.pointer("/output/data").and_then(Value::as_array) {
            let mut bytes = Vec::with_capacity(values.len());
            for value in values {
                let Some(raw) = value.as_u64().and_then(|raw| u8::try_from(raw).ok()) else {
                    return Ok(None);
                };
                bytes.push(raw);
            }
            return Ok((!bytes.is_empty()).then_some(bytes));
        }
        if let Some(encoded) = result.pointer("/output/content").and_then(Value::as_str) {
            if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(encoded) {
                return Ok((!bytes.is_empty()).then_some(bytes));
            }
        }
        Ok(None)
    }
}

impl BrowserToolExecutor for ProductionBrowserToolExecutor {
    fn execute(
        &self,
        spec: &BrowserToolSpec,
        args: &Map<String, Value>,
        tool_call_id: &str,
    ) -> Result<BrowserDriverOutput, ProviderSessionError> {
        if let Some(auto_review) = self.auto_review.as_ref() {
            auto_review(spec, args, tool_call_id)?;
        }
        self.ensure_driver_uploaded(tool_call_id)?;
        let window_index = self.box_resources.browser_window_index()?;
        let invocation = build_browser_driver_invocation(
            window_index,
            &self.default_view_id,
            spec.op,
            tool_call_id,
            args,
            spec.skip_screenshot,
        );
        let result_path = format!(
            "{SAND_BROWSER_DRIVER_BOX_DIR}/result-{}.txt",
            sanitize_for_box_path(tool_call_id)
        );
        let shell_command = format!(
            "rm -f {result_path} && {} > {result_path} 2>&1",
            invocation.shell_command
        );
        self.ensure_shell_success(
            self.execute_shell(RunnerBoxShellRequest {
                command: shell_command,
                working_directory: "/workspace".into(),
                tool_call_id: format!("{tool_call_id}:browser-driver-run"),
                is_background: false,
                block_until_ms: None,
            })?,
            "run browser driver",
        )?;
        let stdout = self.read_text_file(
            &result_path,
            &format!("{tool_call_id}:browser-driver-result"),
        )?;
        let response = parse_driver_response(&stdout).ok_or_else(|| {
            ProviderSessionError::Tool(
                "Browser driver produced no parseable result".into(),
            )
        })?;

        let image_b64 = if response.ok && response.screenshot == Some(true) {
            match invocation.screenshot_path.as_deref() {
                Some(path) => {
                    let bytes = self.read_binary_file(
                        path,
                        &format!("{tool_call_id}:browser-driver-screenshot"),
                    )?;
                    bytes.and_then(|bytes| {
                        let mime = browser_image_mime_type(&bytes, path)?;
                        if let Some(persist_image) = self.persist_image.as_ref() {
                            persist_image(&bytes, mime);
                        }
                        Some(base64::engine::general_purpose::STANDARD.encode(bytes))
                    })
                }
                None => None,
            }
        } else {
            None
        };
        let output = render_driver_response(&response, image_b64);
        if spec.can_navigate && !output.is_error {
            if let Some(on_possible_navigation) = self.on_possible_navigation.as_ref() {
                on_possible_navigation(&response);
            }
        }
        Ok(output)
    }
}

pub trait BrowserToolExecutor: Send + Sync {
    fn execute(
        &self,
        spec: &BrowserToolSpec,
        args: &Map<String, Value>,
        tool_call_id: &str,
    ) -> Result<BrowserDriverOutput, ProviderSessionError>;
}

pub struct SandBrowserToolBridge {
    delegate: Arc<dyn RoutedToolBridge>,
    executor: Arc<dyn BrowserToolExecutor>,
}

impl SandBrowserToolBridge {
    pub fn new(
        delegate: Arc<dyn RoutedToolBridge>,
        executor: Arc<dyn BrowserToolExecutor>,
    ) -> Self {
        Self { delegate, executor }
    }
}

impl RoutedToolBridge for SandBrowserToolBridge {
    fn list_tools(&self) -> Result<Vec<RoutedToolDefinition>, ProviderSessionError> {
        let specs = browser_tool_specs();
        let names = specs.iter().map(|spec| spec.name).collect::<Vec<_>>();
        let mut delegated = self.delegate.list_tools()?;
        delegated.retain(|tool| {
            !names.contains(&tool.name.as_str())
                && !names.contains(&tool.tool_name.as_str())
        });
        let mut tools = specs
            .iter()
            .map(browser_tool_definition)
            .collect::<Vec<_>>();
        tools.extend(delegated);
        Ok(tools)
    }

    fn call_tool(
        &self,
        tool: &RoutedToolDefinition,
        args: Value,
        tool_call_id: &str,
    ) -> Result<Value, ProviderSessionError> {
        let specs = browser_tool_specs();
        let effective = if specs.iter().any(|spec| spec.name == tool.name) {
            tool.name.as_str()
        } else {
            tool.tool_name.as_str()
        };
        let Some(spec) = specs.iter().find(|spec| spec.name == effective) else {
            return self.delegate.call_tool(tool, args, tool_call_id);
        };
        let object = args
            .as_object()
            .ok_or_else(|| ProviderSessionError::Tool(format!(
                "{} arguments must be an object",
                spec.name
            )))?;
        validate_browser_arguments(&spec.schema, object)
            .map_err(|error| ProviderSessionError::Tool(error.to_string()))?;
        let output = self.executor.execute(spec, object, tool_call_id)?;
        Ok(json!({
            "text": output.text,
            "imageB64": output.image_b64,
            "isError": output.is_error,
            "viewId": output.view_id,
            "generation": output.generation,
            "frameName": output.frame_name,
            "frameUrl": output.frame_url,
        }))
    }
}

fn browser_tool_definition(spec: &BrowserToolSpec) -> RoutedToolDefinition {
    let mut properties = Map::new();
    for key in &spec.schema.required {
        properties.insert((*key).to_string(), json!({}));
    }
    for (key, values) in &spec.schema.enum_values {
        properties.insert((*key).to_string(), json!({"type":"string","enum":values}));
    }
    properties.entry("viewId").or_insert_with(|| json!({"type":"string"}));
    properties
        .entry("expectedGeneration")
        .or_insert_with(|| json!({"type":"string","minLength":1,"maxLength":240}));
    properties.entry("frameName").or_insert_with(|| json!({"type":"string","minLength":1,"maxLength":240}));
    properties.entry("frameUrl").or_insert_with(|| json!({"type":"string","minLength":1,"maxLength":2048}));
    properties.insert("filePath".into(), json!({"type":"string","minLength":1,"maxLength":4096}));
    RoutedToolDefinition {
        name: spec.name.into(),
        provider_identifier: "fabushi-runner".into(),
        tool_name: spec.name.into(),
        description: Some(spec.description.into()),
        input_schema: json!({
            "type":"object",
            "required":spec.schema.required,
            "additionalProperties":true,
            "properties":properties,
        }),
    }
}

fn spec(
    id: &'static str,
    name: &'static str,
    op: &'static str,
    description: &'static str,
    required: &[&'static str],
    enum_values: &[(&'static str, &[&'static str])],
    can_navigate: bool,
    skip_screenshot: bool,
) -> BrowserToolSpec {
    BrowserToolSpec {
        id,
        name,
        description,
        op,
        schema: BrowserToolSchema {
            required: required.to_vec(),
            enum_values: enum_values
                .iter()
                .map(|(key, values)| (*key, values.to_vec()))
                .collect(),
        },
        can_navigate,
        skip_screenshot,
    }
}

fn string_field(object: &Map<String, Value>, key: &str) -> Option<String> {
    object.get(key).and_then(Value::as_str).map(str::to_string)
}

fn string_ref<'a>(object: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    object.get(key).and_then(Value::as_str)
}

fn string_array(object: &Map<String, Value>, key: &str) -> Option<Vec<String>> {
    let values = object.get(key)?.as_array()?;
    Some(
        values
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
    )
}

fn next_screenshot_nonce() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NONCE: AtomicU64 = AtomicU64::new(0);
    NONCE.fetch_add(1, Ordering::Relaxed)
}

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}
