use chrono::{NaiveDate, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use url::Url;

const AI_KEY_DPAPI_ENTROPY: &[u8] = b"CleanDisk.AI.ApiKey.v1";
const MAX_AI_KEY_BYTES: usize = 4096;
const MAX_AI_KEY_BLOB_BYTES: usize = 64 * 1024;

const DEFAULT_MAX_MODELS: usize = 6;
const RECENCY_TIGHT_DAYS: i64 = 210;
const RECENCY_LOOSE_DAYS: i64 = 365;
const ABSOLUTE_STALE_DAYS: i64 = 540;
const SECONDS_PER_DAY: i64 = 86_400;
const MAX_CHAT_RESPONSE_BYTES: usize = 256 * 1024;
const MAX_MODELS_RESPONSE_BYTES: usize = 2 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum FolderSignal {
    Cache,
    Logs,
    CrashReports,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ObservedFolderAiMeta {
    pub sanitized_path: String,
    pub location_kind: String,
    pub sampled_files: u64,
    pub sampled_size_mib: f64,
    pub truncated: bool,
    #[serde(default)]
    pub top_extensions: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub newest_age_days: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oldest_age_days: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub largest_file_mib: Option<f64>,
    pub nested_dir_count: u64,
    pub has_db_files: bool,
    pub has_config_or_cred: bool,
    pub has_executables: bool,
    pub has_user_docs: bool,
    pub has_locked_sample: bool,
}

#[derive(Serialize, Deserialize)]
struct FolderEvidence {
    id: usize,
    signal: FolderSignal,
    size_mib: u64,
    files: u64,
    in_app_data: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sanitized_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    location_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    top_extensions: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    newest_age_days: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    oldest_age_days: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    largest_file_mib: Option<f64>,
    #[serde(default)]
    nested_dir_count: u64,
    #[serde(default)]
    has_db_files: bool,
    #[serde(default)]
    has_config_or_cred: bool,
    #[serde(default)]
    has_executables: bool,
    #[serde(default)]
    has_user_docs: bool,
    #[serde(default)]
    has_locked_sample: bool,
    #[serde(default)]
    truncated: bool,
}

#[derive(Deserialize)]
pub struct CleanupReviewRequest {
    endpoint: String,
    model: String,
    api_key: String,
    language: String,
    items: Vec<FolderEvidence>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FolderAdvice {
    pub id: usize,
    #[serde(default = "default_folder_verdict")]
    pub verdict: String,
    pub advice: String,
}

fn default_folder_verdict() -> String {
    "review".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CleanupCandidateEvidence {
    pub id: usize,
    pub rule_id: String,
    pub name: String,
    pub description: String,
    pub tier: String,
    pub category: String,
    pub action: String,
    pub rebuild_cost: String,
    pub size_mib: u64,
    pub files: u64,
    pub dir_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_age_days: Option<u64>,
    #[serde(default)]
    pub need_admin: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required_closed_processes: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sample_folders: Vec<ObservedFolderAiMeta>,
}

#[derive(Deserialize)]
pub struct CandidateImpactRequest {
    endpoint: String,
    model: String,
    api_key: String,
    language: String,
    items: Vec<CleanupCandidateEvidence>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CandidateImpactAssessment {
    pub id: usize,
    #[serde(default = "default_impact_verdict")]
    pub verdict: String,
    pub impact: String,
    pub recovery: String,
    pub recommendation: String,
}

fn default_impact_verdict() -> String {
    "clean_with_caution".to_string()
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AiWorkspaceScope {
    DiskAnalysis,
    SmartCleanup,
    AppUninstall,
    Specialists,
    Duplicates,
    AndroidStorage,
    Migration,
    Processes,
    Startup,
    Device,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiContextMetric {
    pub key: String,
    pub value: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiContextItem {
    pub id: usize,
    pub label: String,
    pub category: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_mib: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delta_mib: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub age_days: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub risk_tag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ThinkingParamStyle {
    ReasoningEffort,
    ThinkingToggle,
    EnableThinkingBool,
    #[default]
    None,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ThinkingSupportSource {
    ApiMetadata,
    OfficialSpec,
    LiveProbe,
    #[default]
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct ModelThinkingCapability {
    pub configurable: bool,
    pub param_style: ThinkingParamStyle,
    #[serde(default)]
    pub levels: Vec<String>,
    pub source: ThinkingSupportSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note_zh: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note_en: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ProbeThinkingRequest {
    pub endpoint: String,
    pub model: String,
    pub api_key: String,
}

#[derive(Debug, Deserialize)]
pub struct WorkspaceAiRequest {
    pub endpoint: String,
    pub model: String,
    pub api_key: String,
    pub language: String,
    pub scope: AiWorkspaceScope,
    #[serde(default)]
    pub summary_metrics: Vec<AiContextMetric>,
    #[serde(default)]
    pub items: Vec<AiContextItem>,
    #[serde(default)]
    pub user_question: Option<String>,
    #[serde(default)]
    pub thinking_level: Option<String>,
    #[serde(default)]
    pub thinking_param_style: Option<ThinkingParamStyle>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AiRiskLevel {
    Low,
    Medium,
    High,
    Info,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiItemFinding {
    pub id: usize,
    pub risk: AiRiskLevel,
    pub advice: String,
    pub verify_step: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceAiResponse {
    pub summary: String,
    pub priority_tip: String,
    pub items: Vec<AiItemFinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied_thinking_level: Option<String>,
    #[serde(default)]
    pub thinking_fallback: bool,
}

#[derive(Debug, Serialize)]
struct SanitizedWorkspacePayload {
    scope: AiWorkspaceScope,
    summary_metrics: Vec<AiContextMetric>,
    items: Vec<AiContextItem>,
    #[serde(skip_serializing_if = "Option::is_none")]
    question: Option<String>,
}

#[derive(Deserialize)]
pub struct FetchModelsRequest {
    endpoint: String,
    api_key: String,
    max_models: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AiModelInfo {
    pub id: String,
    pub label: String,
    pub owned_by: Option<String>,
    pub release_date: Option<String>,
    pub created: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<ModelThinkingCapability>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FetchModelsResponse {
    pub api_version: String,
    pub resolved_base_url: String,
    pub checked_url: String,
    pub total_fetched: usize,
    pub filtered_out: usize,
    pub models: Vec<AiModelInfo>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AuthStyle {
    Bearer,
    GoogleApiKey,
}

#[derive(Debug, Clone)]
struct ProbeCandidate {
    api_version: String,
    resolved_base_url: String,
    models_url: Url,
    auth: AuthStyle,
}

fn validate_api_key(key: &str) -> Result<(), String> {
    if key.is_empty() || key.len() > 1024 || !key.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Err("API Key 格式无效，请检查是否包含空格或换行".into());
    }
    Ok(())
}

fn parse_https_endpoint(raw: &str) -> Result<Url, String> {
    let endpoint = Url::parse(raw.trim()).map_err(|_| "API 地址无效，请输入完整的 HTTPS 地址")?;
    if endpoint.scheme() != "https"
        || endpoint.host_str().is_none()
        || !endpoint.username().is_empty()
        || endpoint.password().is_some()
        || endpoint.query().is_some()
        || endpoint.fragment().is_some()
    {
        return Err("请填写有效的 HTTPS API 基础地址（不含认证信息或查询参数）".into());
    }
    Ok(endpoint)
}

fn normalize_base_path(path: &str) -> String {
    let mut p = path.trim_end_matches('/').to_string();
    for suffix in ["/chat/completions", "/completions", "/models"] {
        if let Some(stripped) = p.strip_suffix(suffix) {
            p = stripped.trim_end_matches('/').to_string();
            break;
        }
    }
    p
}

fn detect_version_label(path: &str) -> Option<String> {
    let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    for (idx, seg) in segs.iter().enumerate() {
        let low = seg.to_ascii_lowercase();
        let is_ver = (low.starts_with('v')
            && low.len() >= 2
            && low.as_bytes()[1].is_ascii_digit()
            && low[1..]
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'.'))
            || low == "openai";
        if is_ver {
            if let Some(next) = segs.get(idx + 1) {
                if next.eq_ignore_ascii_case("openai") {
                    return Some(format!("{low}/openai"));
                }
            }
            return Some(low);
        }
    }
    None
}

fn build_url_with_path(base: &Url, path: &str) -> Url {
    let mut u = base.clone();
    u.set_path(path);
    u
}

fn build_model_probe_candidates(endpoint: &Url) -> Vec<ProbeCandidate> {
    let host = endpoint.host_str().unwrap_or_default().to_ascii_lowercase();
    let base_path = normalize_base_path(endpoint.path());
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    let mut push = |version: &str, resolved_path: &str, models_path: &str, auth: AuthStyle| {
        let models_url = build_url_with_path(endpoint, models_path);
        let key = format!("{}|{:?}", models_url.as_str(), auth);
        if seen.insert(key) {
            let resolved = build_url_with_path(endpoint, resolved_path);
            out.push(ProbeCandidate {
                api_version: version.to_string(),
                resolved_base_url: resolved.as_str().trim_end_matches('/').to_string(),
                models_url,
                auth,
            });
        }
    };

    if let Some(ver) = detect_version_label(&base_path) {
        if host == "generativelanguage.googleapis.com"
            && !base_path.to_ascii_lowercase().ends_with("/openai")
        {
            let openai_base = format!("{base_path}/openai");
            push(
                &format!("{ver}/openai"),
                &openai_base,
                &format!("{openai_base}/models"),
                AuthStyle::Bearer,
            );
            push(
                &ver,
                &openai_base,
                &format!("{base_path}/models"),
                AuthStyle::GoogleApiKey,
            );
        } else {
            push(
                &ver,
                &base_path,
                &format!("{base_path}/models"),
                AuthStyle::Bearer,
            );
        }
        return out;
    }

    // No explicit version segment in user-supplied base path -> probe known versioned roots first.
    if host == "generativelanguage.googleapis.com" {
        push(
            "v1beta/openai",
            "/v1beta/openai",
            "/v1beta/openai/models",
            AuthStyle::Bearer,
        );
        push(
            "v1beta",
            "/v1beta/openai",
            "/v1beta/models",
            AuthStyle::GoogleApiKey,
        );
    } else if host == "open.bigmodel.cn" {
        push(
            "v4",
            "/api/paas/v4",
            "/api/paas/v4/models",
            AuthStyle::Bearer,
        );
    } else if host == "dashscope.aliyuncs.com" || host == "dashscope-intl.aliyuncs.com" {
        push(
            "v1",
            "/compatible-mode/v1",
            "/compatible-mode/v1/models",
            AuthStyle::Bearer,
        );
    } else if host == "openrouter.ai" && base_path.is_empty() {
        push("v1", "/api/v1", "/api/v1/models", AuthStyle::Bearer);
    }

    let v1_base = format!("{base_path}/v1");
    push(
        "v1",
        &v1_base,
        &format!("{v1_base}/models"),
        AuthStyle::Bearer,
    );

    let root_models = if base_path.is_empty() {
        "/models".to_string()
    } else {
        format!("{base_path}/models")
    };
    push(
        "default",
        if base_path.is_empty() { "" } else { &base_path },
        &root_models,
        AuthStyle::Bearer,
    );

    out
}

#[derive(Debug, Clone)]
struct RawModelRecord {
    id: String,
    label: String,
    owned_by: Option<String>,
    created: Option<i64>,
    explicitly_deprecated: bool,
    supports_chat: bool,
    thinking_meta: Option<ModelThinkingCapability>,
}

const CANONICAL_EFFORT_ORDER: &[&str] = &[
    "off", "none", "minimal", "low", "medium", "high", "xhigh", "max", "on",
];

fn normalize_thinking_level_token(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "none" => Some("none"),
        "minimal" => Some("minimal"),
        "low" => Some("low"),
        "medium" | "med" => Some("medium"),
        "high" => Some("high"),
        "xhigh" | "extra_high" | "extra-high" => Some("xhigh"),
        "max" => Some("max"),
        "off" | "disabled" | "disable" => Some("off"),
        "on" | "enabled" | "enable" => Some("on"),
        _ => None,
    }
}

fn sort_and_dedup_levels(tokens: impl IntoIterator<Item = &'static str>) -> Vec<String> {
    let set: HashSet<&'static str> = tokens.into_iter().collect();
    CANONICAL_EFFORT_ORDER
        .iter()
        .copied()
        .filter(|lvl| set.contains(lvl))
        .map(str::to_string)
        .collect()
}

fn parse_level_array_value(val: &serde_json::Value) -> Option<Vec<String>> {
    let arr = val.as_array()?;
    let tokens: Vec<&'static str> = arr
        .iter()
        .filter_map(|v| v.as_str().and_then(normalize_thinking_level_token))
        .collect();
    let levels = sort_and_dedup_levels(tokens);
    (levels.len() >= 2).then_some(levels)
}

/// Extracts ONLY explicit thinking/reasoning capability declarations from a provider's `/models` JSON object.
/// Never guesses effort levels from bare `thinking: true` booleans.
fn extract_thinking_from_model_json(
    obj: &serde_json::Map<String, serde_json::Value>,
) -> Option<ModelThinkingCapability> {
    const LEVEL_KEYS: &[&str] = &[
        "reasoning_effort_levels",
        "supported_reasoning_efforts",
        "reasoning_efforts",
        "thinking_levels",
        "supported_thinking_levels",
        "effort_levels",
    ];
    let containers: [Option<&serde_json::Map<String, serde_json::Value>>; 4] = [
        Some(obj),
        obj.get("capabilities").and_then(|v| v.as_object()),
        obj.get("reasoning").and_then(|v| v.as_object()),
        obj.get("thinking").and_then(|v| v.as_object()),
    ];

    for container in containers.into_iter().flatten() {
        for key in LEVEL_KEYS {
            if let Some(levels) = container.get(*key).and_then(parse_level_array_value) {
                let is_binary_toggle = levels.len() == 2 && levels[0] == "off" && levels[1] == "on";
                return Some(ModelThinkingCapability {
                    configurable: true,
                    param_style: if is_binary_toggle && !key.contains("effort") {
                        ThinkingParamStyle::ThinkingToggle
                    } else {
                        ThinkingParamStyle::ReasoningEffort
                    },
                    levels,
                    source: ThinkingSupportSource::ApiMetadata,
                    note_zh: None,
                    note_en: None,
                });
            }
        }
    }

    // OpenRouter / compatible gateways expose exact supported request parameter names.
    if let Some(params) = obj.get("supported_parameters").and_then(|v| v.as_array()) {
        let names: HashSet<String> = params
            .iter()
            .filter_map(|v| v.as_str().map(|s| s.trim().to_ascii_lowercase()))
            .collect();
        if !names.is_empty() {
            if names.contains("enable_thinking") {
                return Some(ModelThinkingCapability {
                    configurable: true,
                    param_style: ThinkingParamStyle::EnableThinkingBool,
                    levels: vec!["off".into(), "on".into()],
                    source: ThinkingSupportSource::ApiMetadata,
                    note_zh: None,
                    note_en: None,
                });
            }
            if names.contains("reasoning_effort") || names.contains("reasoning") {
                return Some(ModelThinkingCapability {
                    configurable: true,
                    param_style: ThinkingParamStyle::ReasoningEffort,
                    levels: vec!["low".into(), "medium".into(), "high".into()],
                    source: ThinkingSupportSource::ApiMetadata,
                    note_zh: None,
                    note_en: None,
                });
            }
            return Some(ModelThinkingCapability {
                configurable: false,
                param_style: ThinkingParamStyle::None,
                levels: Vec::new(),
                source: ThinkingSupportSource::ApiMetadata,
                note_zh: Some("接口声明此模型不支持推理强度调节".into()),
                note_en: Some("Provider reports no reasoning controls for this model".into()),
            });
        }
    }

    // Explicit negative declarations (never fabricate positive levels from a bare true boolean).
    for flag in [
        "supports_reasoning",
        "supports_thinking",
        "thinking",
        "reasoning",
    ] {
        if obj.get(flag).and_then(|v| v.as_bool()) == Some(false) {
            return Some(ModelThinkingCapability {
                configurable: false,
                param_style: ThinkingParamStyle::None,
                levels: Vec::new(),
                source: ThinkingSupportSource::ApiMetadata,
                note_zh: Some("接口声明此模型无推理模式".into()),
                note_en: Some("Provider reports this model has no reasoning mode".into()),
            });
        }
    }
    if let Some(caps) = obj.get("capabilities").and_then(|v| v.as_object()) {
        for flag in ["reasoning", "thinking"] {
            if caps.get(flag).and_then(|v| v.as_bool()) == Some(false) {
                return Some(ModelThinkingCapability {
                    configurable: false,
                    param_style: ThinkingParamStyle::None,
                    levels: Vec::new(),
                    source: ThinkingSupportSource::ApiMetadata,
                    note_zh: Some("接口声明此模型无推理模式".into()),
                    note_en: Some("Provider reports this model has no reasoning mode".into()),
                });
            }
        }
    }

    None
}

/// Strictly documented official API specs for known model families & endpoints.
/// Unknown or unverified models explicitly return `Unknown` (never guessed).
fn infer_official_thinking_spec(host: &str, model_id: &str) -> ModelThinkingCapability {
    let host_low = host.trim().to_ascii_lowercase();
    let full = model_id.trim().to_ascii_lowercase();
    let base = full.rsplit('/').next().unwrap_or(&full);
    let base = base.split(':').next().unwrap_or(base);

    // DeepSeek official API
    if base == "deepseek-reasoner" || starts_with_model_token(base, "deepseek-r1") {
        return ModelThinkingCapability {
            configurable: false,
            param_style: ThinkingParamStyle::None,
            levels: Vec::new(),
            source: ThinkingSupportSource::OfficialSpec,
            note_zh: Some("固定深度推理模式，不支持调节强度".into()),
            note_en: Some("Fixed reasoning mode (not configurable)".into()),
        };
    }
    if host_low == "api.deepseek.com" && base == "deepseek-chat" {
        return ModelThinkingCapability {
            configurable: true,
            param_style: ThinkingParamStyle::ThinkingToggle,
            levels: vec!["off".into(), "on".into()],
            source: ThinkingSupportSource::OfficialSpec,
            note_zh: None,
            note_en: None,
        };
    }

    // OpenAI reasoning & non-reasoning documented families
    if base == "o3"
        || base.starts_with("o3-")
        || base == "o4-mini"
        || base.starts_with("o4-mini-")
        || (starts_with_model_token(base, "gpt-5") && !base.contains("chat-latest"))
    {
        return ModelThinkingCapability {
            configurable: true,
            param_style: ThinkingParamStyle::ReasoningEffort,
            levels: vec!["low".into(), "medium".into(), "high".into()],
            source: ThinkingSupportSource::OfficialSpec,
            note_zh: None,
            note_en: None,
        };
    }
    if starts_with_model_token(base, "gpt-4o") || starts_with_model_token(base, "gpt-4.1") {
        return ModelThinkingCapability {
            configurable: false,
            param_style: ThinkingParamStyle::None,
            levels: Vec::new(),
            source: ThinkingSupportSource::OfficialSpec,
            note_zh: Some("标准对话模型，无推理强度选项".into()),
            note_en: Some("Standard chat model without reasoning levels".into()),
        };
    }

    // Google Gemini OpenAI-compatible endpoint
    if host_low == "generativelanguage.googleapis.com" {
        if base.starts_with("gemini-2.5-flash") {
            return ModelThinkingCapability {
                configurable: true,
                param_style: ThinkingParamStyle::ReasoningEffort,
                levels: vec!["none".into(), "low".into(), "medium".into(), "high".into()],
                source: ThinkingSupportSource::OfficialSpec,
                note_zh: None,
                note_en: None,
            };
        }
        if base.starts_with("gemini-2.5-pro") || starts_with_model_token(base, "gemini-3") {
            return ModelThinkingCapability {
                configurable: true,
                param_style: ThinkingParamStyle::ReasoningEffort,
                levels: vec!["low".into(), "medium".into(), "high".into()],
                source: ThinkingSupportSource::OfficialSpec,
                note_zh: None,
                note_en: None,
            };
        }
    }

    // Alibaba DashScope Qwen3
    if (host_low == "dashscope.aliyuncs.com" || host_low == "dashscope-intl.aliyuncs.com")
        && starts_with_model_token(base, "qwen3")
    {
        return ModelThinkingCapability {
            configurable: true,
            param_style: ThinkingParamStyle::EnableThinkingBool,
            levels: vec!["off".into(), "on".into()],
            source: ThinkingSupportSource::OfficialSpec,
            note_zh: None,
            note_en: None,
        };
    }

    // Zhipu GLM-4.5+ / GLM-5
    if host_low == "open.bigmodel.cn"
        && (starts_with_model_token(base, "glm-4.5")
            || starts_with_model_token(base, "glm-4.6")
            || starts_with_model_token(base, "glm-4.7")
            || starts_with_model_token(base, "glm-5"))
    {
        return ModelThinkingCapability {
            configurable: true,
            param_style: ThinkingParamStyle::ThinkingToggle,
            levels: vec!["off".into(), "on".into()],
            source: ThinkingSupportSource::OfficialSpec,
            note_zh: None,
            note_en: None,
        };
    }

    ModelThinkingCapability {
        configurable: false,
        param_style: ThinkingParamStyle::None,
        levels: Vec::new(),
        source: ThinkingSupportSource::Unknown,
        note_zh: Some("接口未声明推理强度，可点击检测".into()),
        note_en: Some("Not declared by API; click Probe to check".into()),
    }
}

fn resolve_thinking_capability(
    host: &str,
    model_id: &str,
    api_meta: Option<ModelThinkingCapability>,
) -> ModelThinkingCapability {
    api_meta.unwrap_or_else(|| infer_official_thinking_spec(host, model_id))
}

fn extract_allowed_effort_levels_from_error(msg: &str) -> Option<Vec<String>> {
    let low = msg.to_ascii_lowercase();
    let mentions_enum_hint = low.contains("supported")
        || low.contains("expected")
        || low.contains("allowed")
        || low.contains("one of")
        || low.contains("must be")
        || low.contains("valid")
        || low.contains("enum")
        || low.contains("options");
    if !mentions_enum_hint {
        return None;
    }
    let mut found = Vec::new();
    for raw_tok in low.split(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-') {
        if let Some(norm) = match raw_tok {
            "none" => Some("none"),
            "minimal" => Some("minimal"),
            "low" => Some("low"),
            "medium" => Some("medium"),
            "high" => Some("high"),
            "xhigh" | "extra_high" | "extra-high" => Some("xhigh"),
            "max" => Some("max"),
            _ => None,
        } {
            found.push(norm);
        }
    }
    let levels = sort_and_dedup_levels(found);
    // Avoid false positives when generic prose merely contains unrelated words: require >= 2 real levels including low/medium/high.
    if levels.len() >= 2
        && levels
            .iter()
            .any(|l| matches!(l.as_str(), "low" | "medium" | "high"))
    {
        Some(levels)
    } else {
        None
    }
}

fn error_indicates_thinking_toggle(msg: &str) -> bool {
    let low = msg.to_ascii_lowercase();
    (low.contains("enabled") && low.contains("disabled"))
        || (low.contains("thinking") && low.contains("type") && low.contains("enabled"))
}

fn is_thinking_param_rejection(status: u32, detail: Option<&str>) -> bool {
    if !matches!(status, 400 | 422) {
        return false;
    }
    let Some(msg) = detail else {
        return false;
    };
    let low = msg.to_ascii_lowercase();
    low.contains("reasoning_effort")
        || low.contains("enable_thinking")
        || (low.contains("thinking")
            && (low.contains("unsupported")
                || low.contains("unknown")
                || low.contains("invalid")
                || low.contains("unexpected")
                || low.contains("not support")
                || low.contains("extra")))
        || (low.contains("reasoning")
            && (low.contains("unsupported")
                || low.contains("unknown")
                || low.contains("not support")))
}

fn apply_thinking_param(
    body: &mut serde_json::Value,
    host: &str,
    model_id: &str,
    level: Option<&str>,
    style_hint: Option<ThinkingParamStyle>,
) -> Option<String> {
    let normalized = level
        .map(str::trim)
        .filter(|s| {
            !s.is_empty() && !s.eq_ignore_ascii_case("auto") && !s.eq_ignore_ascii_case("default")
        })
        .and_then(normalize_thinking_level_token);

    let Some(lvl) = normalized else {
        // Fast-by-default path when user leaves reasoning on "Default (Auto)" so routine
        // storage/diagnostics reviews finish in 2-5s instead of burning 30s on silent CoT.
        let inferred = infer_official_thinking_spec(host, model_id);
        if inferred.configurable {
            match inferred.param_style {
                ThinkingParamStyle::ThinkingToggle => {
                    body["thinking"] = serde_json::json!({ "type": "disabled" });
                    return Some("off".to_string());
                }
                ThinkingParamStyle::EnableThinkingBool => {
                    body["enable_thinking"] = serde_json::json!(false);
                    return Some("off".to_string());
                }
                ThinkingParamStyle::ReasoningEffort => {
                    let fast_lvl = if inferred.levels.iter().any(|l| l == "low") {
                        "low"
                    } else if inferred.levels.iter().any(|l| l == "minimal") {
                        "minimal"
                    } else {
                        return None;
                    };
                    body["reasoning_effort"] = serde_json::json!(fast_lvl);
                    return Some(fast_lvl.to_string());
                }
                ThinkingParamStyle::None => {}
            }
        }
        return None;
    };

    let inferred = infer_official_thinking_spec(host, model_id);
    let style = match style_hint {
        Some(ThinkingParamStyle::None) | None => {
            if inferred.param_style != ThinkingParamStyle::None {
                inferred.param_style
            } else if matches!(lvl, "off" | "on") {
                ThinkingParamStyle::ThinkingToggle
            } else {
                ThinkingParamStyle::ReasoningEffort
            }
        }
        Some(explicit) => explicit,
    };

    match style {
        ThinkingParamStyle::ReasoningEffort => {
            let api_val = match lvl {
                "off" => "none",
                "on" => "medium",
                other => other,
            };
            body["reasoning_effort"] = serde_json::json!(api_val);
            Some(api_val.to_string())
        }
        ThinkingParamStyle::ThinkingToggle => {
            let enabled = !matches!(lvl, "off" | "none");
            body["thinking"] = serde_json::json!({
                "type": if enabled { "enabled" } else { "disabled" }
            });
            Some(if enabled { "on" } else { "off" }.to_string())
        }
        ThinkingParamStyle::EnableThinkingBool => {
            let enabled = !matches!(lvl, "off" | "none");
            body["enable_thinking"] = serde_json::json!(enabled);
            Some(if enabled { "on" } else { "off" }.to_string())
        }
        ThinkingParamStyle::None => None,
    }
}

#[tauri::command]
pub fn get_model_thinking_capability(endpoint: String, model: String) -> ModelThinkingCapability {
    let host = Url::parse(endpoint.trim())
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_default();
    infer_official_thinking_spec(&host, &model)
}

#[tauri::command]
pub async fn probe_model_thinking(
    request: ProbeThinkingRequest,
) -> Result<ModelThinkingCapability, String> {
    let api_key = request.api_key.trim().to_string();
    validate_api_key(&api_key)?;
    let model = request.model.trim().to_string();
    if model.is_empty() || model.len() > 160 {
        return Err("请先选择或填写模型 ID".into());
    }
    let endpoint = parse_https_endpoint(&request.endpoint)?;
    let host = endpoint.host_str().unwrap_or_default().to_ascii_lowercase();
    let probe_candidates = build_model_probe_candidates(&endpoint);

    let mut chat_url = endpoint.clone();
    let path = chat_url.path().trim_end_matches('/');
    if !path.ends_with("/chat/completions") {
        let base = path
            .strip_suffix("/models")
            .unwrap_or(path)
            .trim_end_matches('/');
        chat_url.set_path(&format!("{base}/chat/completions"));
    }

    tauri::async_runtime::spawn_blocking(move || {
        // 1. Zero-token check: query `/models/{id}` or `/models` for explicit provider metadata.
        for cand in probe_candidates.iter().take(2) {
            let detail_path = format!(
                "{}/{}",
                cand.models_url.path().trim_end_matches('/'),
                model.trim_start_matches('/')
            );
            let detail_url = build_url_with_path(&cand.models_url, &detail_path);
            if let Ok(resp) = send_https("GET", &detail_url, &api_key, cand.auth, None, 256 * 1024)
            {
                if resp.status == 401 || resp.status == 403 {
                    return Err(format!("API Key 校验失败 (HTTP {})", resp.status));
                }
                if (200..300).contains(&resp.status) {
                    if let Ok(val) = serde_json::from_slice::<serde_json::Value>(&resp.body) {
                        if let Some(obj) = val.as_object() {
                            if let Some(cap) = extract_thinking_from_model_json(obj) {
                                return Ok(cap);
                            }
                        }
                    }
                }
            }
        }

        // 2. If we already have a verified official spec, return it cleanly.
        let official = infer_official_thinking_spec(&host, &model);
        if official.source == ThinkingSupportSource::OfficialSpec {
            return Ok(official);
        }

        // 3. Strict validator probe for `reasoning_effort` (sentinel value avoids false positives on permissive proxies).
        let sentinel_effort = serde_json::json!({
            "model": model,
            "max_tokens": 1,
            "reasoning_effort": "__cleandisk_probe__",
            "messages": [{ "role": "user", "content": "1" }]
        });
        if let Ok(body_bytes) = serde_json::to_vec(&sentinel_effort) {
            let resp = send_https(
                "POST",
                &chat_url,
                &api_key,
                AuthStyle::Bearer,
                Some(&body_bytes),
                64 * 1024,
            )?;
            if resp.status == 401 || resp.status == 403 {
                return Err(format!("API Key 校验失败 (HTTP {})", resp.status));
            }
            if matches!(resp.status, 400 | 422) {
                let raw_text = extract_api_error_message(&resp.body)
                    .unwrap_or_else(|| String::from_utf8_lossy(&resp.body).into_owned());
                if let Some(levels) = extract_allowed_effort_levels_from_error(&raw_text) {
                    return Ok(ModelThinkingCapability {
                        configurable: true,
                        param_style: ThinkingParamStyle::ReasoningEffort,
                        levels,
                        source: ThinkingSupportSource::LiveProbe,
                        note_zh: None,
                        note_en: None,
                    });
                }
            }
        }

        // 4. Strict validator probe for `thinking.type` (`enabled` / `disabled`).
        let sentinel_toggle = serde_json::json!({
            "model": model,
            "max_tokens": 1,
            "thinking": { "type": "__cleandisk_probe__" },
            "messages": [{ "role": "user", "content": "1" }]
        });
        if let Ok(body_bytes) = serde_json::to_vec(&sentinel_toggle) {
            let resp = send_https(
                "POST",
                &chat_url,
                &api_key,
                AuthStyle::Bearer,
                Some(&body_bytes),
                64 * 1024,
            )?;
            if matches!(resp.status, 400 | 422) {
                let raw_text = extract_api_error_message(&resp.body)
                    .unwrap_or_else(|| String::from_utf8_lossy(&resp.body).into_owned());
                if error_indicates_thinking_toggle(&raw_text) {
                    return Ok(ModelThinkingCapability {
                        configurable: true,
                        param_style: ThinkingParamStyle::ThinkingToggle,
                        levels: vec!["off".into(), "on".into()],
                        source: ThinkingSupportSource::LiveProbe,
                        note_zh: None,
                        note_en: None,
                    });
                }
            }
        }

        Ok(ModelThinkingCapability {
            configurable: false,
            param_style: ThinkingParamStyle::None,
            levels: Vec::new(),
            source: ThinkingSupportSource::LiveProbe,
            note_zh: Some("接口未返回可调节的推理强度，已保持默认".into()),
            note_en: Some("API did not report configurable reasoning levels; using default".into()),
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

fn parse_date_string_to_unix(raw: &str) -> Option<i64> {
    let s = raw.trim();
    if s.len() >= 10 {
        if let Ok(d) = NaiveDate::parse_from_str(&s[..10], "%Y-%m-%d") {
            return Utc
                .from_utc_datetime(&d.and_hms_opt(0, 0, 0)?)
                .timestamp()
                .into();
        }
    }
    if s.len() == 8 && s.bytes().all(|b| b.is_ascii_digit()) {
        if let Ok(d) = NaiveDate::parse_from_str(s, "%Y%m%d") {
            return Utc
                .from_utc_datetime(&d.and_hms_opt(0, 0, 0)?)
                .timestamp()
                .into();
        }
    }
    None
}

fn normalize_unix_ts(raw: i64) -> Option<i64> {
    let secs = if raw > 10_000_000_000 {
        raw / 1000
    } else {
        raw
    };
    // Valid AI model release window: 2020-01-01 .. 2040-01-01
    if (1_577_836_800..=2_208_988_800).contains(&secs) {
        Some(secs)
    } else {
        None
    }
}

fn is_json_deprecated(obj: &serde_json::Map<String, serde_json::Value>, now_ts: i64) -> bool {
    for flag in [
        "deprecated",
        "is_deprecated",
        "archived",
        "retired",
        "disabled",
        "is_offline",
        "offline",
        "sunset_reached",
    ] {
        if obj.get(flag).and_then(|v| v.as_bool()) == Some(true) {
            return true;
        }
    }
    for active_flag in ["available", "enabled", "is_active"] {
        if obj.get(active_flag).and_then(|v| v.as_bool()) == Some(false) {
            return true;
        }
    }
    for key in ["status", "lifecycle_status", "state", "deprecation_status"] {
        if let Some(val) = obj.get(key).and_then(|v| v.as_str()) {
            let low = val.trim().to_ascii_lowercase();
            if matches!(
                low.as_str(),
                "deprecated"
                    | "retired"
                    | "sunset"
                    | "disabled"
                    | "inactive"
                    | "archived"
                    | "legacy"
                    | "shutdown"
                    | "discontinued"
                    | "eol"
                    | "eos"
                    | "offline"
            ) {
                return true;
            }
        }
    }
    for key in [
        "deprecation_date",
        "deprecated_at",
        "sunset",
        "sunset_date",
        "end_of_life",
        "end_of_service",
        "offline_at",
        "shutdown_date",
        "eol",
        "eos",
    ] {
        if let Some(val) = obj.get(key) {
            if let Some(ts) = val.as_i64().and_then(normalize_unix_ts) {
                if ts <= now_ts {
                    return true;
                }
            } else if let Some(s) = val.as_str() {
                if let Some(ts) = parse_date_string_to_unix(s) {
                    if ts <= now_ts {
                        return true;
                    }
                }
            }
        }
    }
    false
}

fn parse_models_payload(
    json: &serde_json::Value,
    now_ts: i64,
) -> Result<Vec<RawModelRecord>, String> {
    let mut records = Vec::new();

    if let Some(arr) = json
        .get("data")
        .and_then(|v| v.as_array())
        .or_else(|| json.as_array())
    {
        for item in arr {
            let Some(obj) = item.as_object() else {
                continue;
            };
            let Some(id) = obj.get("id").and_then(|v| v.as_str()).map(str::trim) else {
                continue;
            };
            if id.is_empty() {
                continue;
            }
            let id = id.strip_prefix("models/").unwrap_or(id).to_string();
            let label = obj
                .get("name")
                .or_else(|| obj.get("display_name"))
                .or_else(|| obj.get("displayName"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&id)
                .to_string();
            let owned_by = obj
                .get("owned_by")
                .or_else(|| obj.get("provider"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let created = obj
                .get("created")
                .or_else(|| obj.get("created_at"))
                .and_then(|v| {
                    v.as_i64()
                        .and_then(normalize_unix_ts)
                        .or_else(|| v.as_str().and_then(parse_date_string_to_unix))
                });
            let supports_chat = obj
                .get("architecture")
                .and_then(|a| a.get("output_modalities"))
                .and_then(|m| m.as_array())
                .map(|mods| mods.iter().any(|x| x.as_str() == Some("text")))
                .unwrap_or(true);
            records.push(RawModelRecord {
                id,
                label,
                owned_by,
                created,
                explicitly_deprecated: is_json_deprecated(obj, now_ts),
                supports_chat,
                thinking_meta: extract_thinking_from_model_json(obj),
            });
        }
        return Ok(records);
    }

    if let Some(arr) = json.get("models").and_then(|v| v.as_array()) {
        for item in arr {
            let Some(obj) = item.as_object() else {
                continue;
            };
            let Some(raw_name) = obj
                .get("name")
                .or_else(|| obj.get("id"))
                .and_then(|v| v.as_str())
                .map(str::trim)
            else {
                continue;
            };
            if raw_name.is_empty() {
                continue;
            }
            let id = raw_name
                .strip_prefix("models/")
                .unwrap_or(raw_name)
                .to_string();
            let label = obj
                .get("displayName")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&id)
                .to_string();
            let supports_chat = obj
                .get("supportedGenerationMethods")
                .and_then(|m| m.as_array())
                .map(|methods| {
                    methods.iter().any(|m| {
                        matches!(
                            m.as_str(),
                            Some("generateContent" | "streamGenerateContent")
                        )
                    })
                })
                .unwrap_or(true);
            let created = obj
                .get("createTime")
                .or_else(|| obj.get("created"))
                .and_then(|v| {
                    v.as_i64()
                        .and_then(normalize_unix_ts)
                        .or_else(|| v.as_str().and_then(parse_date_string_to_unix))
                });
            let desc_deprecated = obj
                .get("description")
                .and_then(|v| v.as_str())
                .map(|d| {
                    let low = d.to_ascii_lowercase();
                    low.contains("deprecated")
                        || low.contains("discontinued")
                        || low.contains("shut down")
                        || low.contains("retired")
                })
                .unwrap_or(false);
            records.push(RawModelRecord {
                id,
                label,
                owned_by: Some("google".to_string()),
                created,
                explicitly_deprecated: is_json_deprecated(obj, now_ts) || desc_deprecated,
                supports_chat,
                thinking_meta: extract_thinking_from_model_json(obj),
            });
        }
        return Ok(records);
    }

    Err("API 返回的模型列表格式不受支持".into())
}

fn starts_with_model_token(base: &str, prefix: &str) -> bool {
    if !base.starts_with(prefix) {
        return false;
    }
    match base.as_bytes().get(prefix.len()) {
        None => true,
        Some(next) => !next.is_ascii_digit(),
    }
}

fn is_non_chat_or_retired_id(model_id: &str) -> bool {
    let full = model_id.trim().to_ascii_lowercase();
    let base = full.rsplit('/').next().unwrap_or(&full);
    let base = base.split(':').next().unwrap_or(base);

    const NON_CHAT_SUBSTRINGS: &[&str] = &[
        "embedding",
        "embed-",
        "-embed",
        "embo-",
        "whisper",
        "tts",
        "t2a-",
        "t2v-",
        "i2v-",
        "s2v-",
        "dall-e",
        "gpt-image",
        "image-gen",
        "image-preview",
        "image-01",
        "imagen",
        "sora",
        "veo",
        "hailuo",
        "video-",
        "music-",
        "seedance",
        "kling",
        "vidu",
        "jimeng",
        "realtime",
        "transcribe",
        "moderation",
        "rerank",
        "babbage",
        "davinci",
        "curie",
        "ada",
        "text-similarity",
        "code-search",
        "audio-preview",
        "-audio",
        "native-audio",
        "flux",
        "stable-diffusion",
        "sdxl",
        "cogview",
        "cogvideo",
        "wanx",
        "paraformer",
        "cosyvoice",
        "sambert",
        "speech",
        "-ocr",
        "lyria",
        "learnlm",
        "robotics",
        "computer-use",
        "deep-research",
        "search-preview",
        "search-api",
        "diarize",
        "canary",
        "codex-mini",
    ];
    if NON_CHAT_SUBSTRINGS.iter().any(|s| base.contains(s)) {
        return true;
    }
    if base == "aqa" || base.starts_with("ft:") || full.starts_with("ft:") {
        return true;
    }

    const RETIRED_MARKERS: &[&str] = &[
        "deprecated",
        "retired",
        "legacy",
        "obsolete",
        "sunset",
        "-instruct",
        "vision-preview",
        "-0301",
        "-0314",
        "-0613",
        "-1106",
        "-0125",
        "-0409",
    ];
    if RETIRED_MARKERS.iter().any(|s| base.contains(s)) {
        return true;
    }

    const RETIRED_EXACT: &[&str] = &[
        "gpt-4",
        "gpt-4-turbo",
        "gpt-4-turbo-preview",
        "chatgpt-4o-latest",
        "o1",
        "gemini-pro",
        "gemini-pro-vision",
        "gemini-ultra",
        "deepseek-coder",
        "grok-beta",
        "grok-vision-beta",
        "mistral-tiny",
    ];
    if RETIRED_EXACT.contains(&base) {
        return true;
    }

    const RETIRED_PREFIXES: &[&str] = &[
        // MiniMax retired series (all < M3 retired as of Nov 2026)
        "abab",
        "minimax-01",
        "minimax-text-01",
        "minimax-vl-01",
        "minimax-m1",
        "minimax-m2",
        // OpenAI retired series
        "gpt-3.5",
        "gpt-4-32k",
        "gpt-4-vision",
        "gpt-4-turbo-2024",
        "gpt-4.5-preview",
        "gpt-4o-2024-05-13",
        "gpt-4o-2024-08-06",
        "gpt-4o-mini-2024-07-18",
        "o1-preview",
        "o1-mini",
        "o1-2024",
        // Google Gemini retired series
        "gemini-1.0",
        "gemini-1.5",
        "gemini-2.0",
        "gemini-exp-11",
        "gemini-exp-12",
        // Anthropic Claude retired series
        "claude-1",
        "claude-2",
        "claude-instant",
        "claude-3",
        // DeepSeek retired series
        "deepseek-v2",
        "deepseek-llm",
        // Qwen / Zhipu / Meta / xAI retired series
        "qwen-1.5",
        "qwen1.5",
        "qwen-2",
        "qwen2",
        "qwen-7b",
        "qwen-14b",
        "qwen-72b",
        "chatglm",
        "glm-3",
        "llama-2",
        "llama2",
        "grok-1",
        "grok-2",
    ];
    if RETIRED_PREFIXES
        .iter()
        .any(|p| starts_with_model_token(base, p))
    {
        return true;
    }

    // Legacy numbered Gemini 001 tags
    if base.starts_with("gemini-") && base.ends_with("-001") {
        return true;
    }

    false
}

/// Extracts an embedded release date from model IDs such as `gpt-4.1-2025-04-14`,
/// `claude-sonnet-4-20250514`, or `gemini-2.5-pro-preview-05-06`.
fn extract_embedded_date_ts(model_id: &str) -> Option<i64> {
    let bytes = model_id.as_bytes();
    // 1. YYYY-MM-DD
    if bytes.len() >= 10 {
        for i in 0..=bytes.len() - 10 {
            if bytes[i + 4] == b'-'
                && bytes[i + 7] == b'-'
                && bytes[i..i + 4].iter().all(u8::is_ascii_digit)
                && bytes[i + 5..i + 7].iter().all(u8::is_ascii_digit)
                && bytes[i + 8..i + 10].iter().all(u8::is_ascii_digit)
            {
                let chunk = &model_id[i..i + 10];
                if let Ok(d) = NaiveDate::parse_from_str(chunk, "%Y-%m-%d") {
                    if (2022..=2035).contains(&d.year_ce().1) {
                        return d
                            .and_hms_opt(0, 0, 0)
                            .map(|dt| Utc.from_utc_datetime(&dt).timestamp());
                    }
                }
            }
        }
    }
    // 2. YYYYMMDD token bounded by non-digits
    if bytes.len() >= 8 {
        for i in 0..=bytes.len() - 8 {
            let left_ok = i == 0 || !bytes[i - 1].is_ascii_digit();
            let right_ok = i + 8 == bytes.len() || !bytes[i + 8].is_ascii_digit();
            if left_ok && right_ok && bytes[i..i + 8].iter().all(u8::is_ascii_digit) {
                let chunk = &model_id[i..i + 8];
                if let Ok(d) = NaiveDate::parse_from_str(chunk, "%Y%m%d") {
                    if (2022..=2035).contains(&d.year_ce().1) {
                        return d
                            .and_hms_opt(0, 0, 0)
                            .map(|dt| Utc.from_utc_datetime(&dt).timestamp());
                    }
                }
            }
        }
    }
    // 3. YYYY-MM token
    if bytes.len() >= 7 {
        for i in 0..=bytes.len() - 7 {
            let left_ok = i == 0 || !bytes[i - 1].is_ascii_digit();
            let right_ok = i + 7 == bytes.len() || !bytes[i + 7].is_ascii_digit();
            if left_ok
                && right_ok
                && bytes[i + 4] == b'-'
                && bytes[i..i + 4].iter().all(u8::is_ascii_digit)
                && bytes[i + 5..i + 7].iter().all(u8::is_ascii_digit)
            {
                if let (Ok(y), Ok(m)) = (
                    model_id[i..i + 4].parse::<i32>(),
                    model_id[i + 5..i + 7].parse::<u32>(),
                ) {
                    if (2022..=2035).contains(&y) && (1..=12).contains(&m) {
                        if let Some(d) = NaiveDate::from_ymd_opt(y, m, 1) {
                            return d
                                .and_hms_opt(0, 0, 0)
                                .map(|dt| Utc.from_utc_datetime(&dt).timestamp());
                        }
                    }
                }
            }
        }
    }
    None
}

use chrono::Datelike;

/// Returns `(family_key, is_dated_snapshot)` so dated snapshots deduplicate neatly under
/// their canonical rolling alias (or keep only the newest dated snapshot if no alias exists).
fn snapshot_family_key(model_id: &str) -> (String, bool) {
    let low = model_id.trim().to_ascii_lowercase();
    let (main, variant_suffix) = match low.split_once(':') {
        Some((a, b)) => (a, Some(b)),
        None => (low.as_str(), None),
    };

    // Strip trailing -YYYY-MM-DD
    if main.len() > 11 {
        let tail = &main[main.len() - 11..];
        let b = tail.as_bytes();
        if b[0] == b'-'
            && b[5] == b'-'
            && b[8] == b'-'
            && b[1..5].iter().all(u8::is_ascii_digit)
            && b[6..8].iter().all(u8::is_ascii_digit)
            && b[9..11].iter().all(u8::is_ascii_digit)
        {
            let key = match variant_suffix {
                Some(s) => format!("{}:{s}", &main[..main.len() - 11]),
                None => main[..main.len() - 11].to_string(),
            };
            return (key, true);
        }
    }

    // Strip trailing -YYYYMMDD
    if main.len() > 9 {
        let tail = &main[main.len() - 9..];
        let b = tail.as_bytes();
        if b[0] == b'-'
            && b[1..9].iter().all(u8::is_ascii_digit)
            && (tail[1..5].starts_with("202") || tail[1..5].starts_with("203"))
        {
            let key = match variant_suffix {
                Some(s) => format!("{}:{s}", &main[..main.len() - 9]),
                None => main[..main.len() - 9].to_string(),
            };
            return (key, true);
        }
    }

    // Strip trailing -MMDD or -YYMM (e.g. -0528, -0324, -2503)
    if main.len() > 5 {
        let tail = &main[main.len() - 5..];
        let b = tail.as_bytes();
        if b[0] == b'-' && b[1..5].iter().all(u8::is_ascii_digit) {
            let num: u32 = tail[1..5].parse().unwrap_or(0);
            let mm = num / 100;
            let dd = num % 100;
            let looks_mmdd = (1..=12).contains(&mm) && (1..=31).contains(&dd);
            let looks_yymm = (23..=35).contains(&mm) && (1..=12).contains(&dd);
            if looks_mmdd || looks_yymm {
                let key = match variant_suffix {
                    Some(s) => format!("{}:{s}", &main[..main.len() - 5]),
                    None => main[..main.len() - 5].to_string(),
                };
                return (key, true);
            }
        }
    }

    (low, false)
}

/// Extracts small semantic version numbers (e.g. `gpt-5.2` -> `[5, 2]`, `gemini-2.5` -> `[2, 5]`)
/// while ignoring dates (`2025`, `0514`), context windows (`128k`), and parameter sizes (`70b`).
fn extract_version_tuple(model_id: &str) -> [u32; 3] {
    let low = model_id.to_ascii_lowercase();
    let base = low.rsplit('/').next().unwrap_or(&low);
    let mut nums = Vec::new();
    let bytes = base.as_bytes();
    let mut i = 0;
    while i < bytes.len() && nums.len() < 3 {
        if bytes[i].is_ascii_digit() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            let next_ch = bytes.get(i).copied().map(|c| c as char);
            let raw = &base[start..i];
            let is_size_or_ctx = matches!(next_ch, Some('k' | 'm' | 'b' | 't'));
            if !is_size_or_ctx && raw.len() <= 2 {
                if let Ok(v) = raw.parse::<u32>() {
                    // Skip month/day segments right after a 4-digit year (e.g. 2025-04-14)
                    let after_year = start >= 5
                        && bytes[start - 1] == b'-'
                        && bytes[start - 5..start - 1].iter().all(u8::is_ascii_digit);
                    if !after_year && v <= 50 {
                        nums.push(v);
                    }
                }
            }
        } else {
            i += 1;
        }
    }
    [
        nums.first().copied().unwrap_or(0),
        nums.get(1).copied().unwrap_or(0),
        nums.get(2).copied().unwrap_or(0),
    ]
}

fn format_unix_date(ts: i64) -> Option<String> {
    Utc.timestamp_opt(ts, 0)
        .single()
        .map(|dt| dt.format("%Y-%m-%d").to_string())
}

/// Extracts `(series_key, major_version)` for automatic generation-window pruning.
/// Examples:
/// - `MiniMax-M4` -> `Some(("minimax-m", 4))`
/// - `MiniMax-M3.1-Flash` -> `Some(("minimax-m", 3))`
/// - `openai/gpt-5.2` -> `Some(("openai/gpt", 5))`
/// - `claude-sonnet-4-5` -> `Some(("claude", 4))`
/// - `deepseek-chat` -> `None` (unversioned rolling alias, always preserved)
fn extract_series_and_major(model_id: &str) -> Option<(String, u32)> {
    let low = model_id.trim().to_ascii_lowercase();
    let (vendor, rest) = match low.rsplit_once('/') {
        Some((v, r)) => (Some(v), r),
        None => (None, low.as_str()),
    };
    let base = rest.split(':').next().unwrap_or(rest);
    let with_vendor = |series: &str| match vendor {
        Some(v) => format!("{v}/{series}"),
        None => series.to_string(),
    };

    // Normalize tier-first and version-first Claude IDs into a single "claude" series.
    if base.starts_with("claude-") {
        let major = extract_version_tuple(base)[0];
        return (major > 0).then(|| (with_vendor("claude"), major));
    }

    let bytes = base.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            let raw = &base[start..i];
            let next_ch = bytes.get(i).copied().map(|c| c as char);
            let is_size_or_ctx = matches!(next_ch, Some('k' | 'm' | 'b' | 't'));
            if is_size_or_ctx || raw.len() > 2 || raw.starts_with('0') {
                return None;
            }
            let major = raw.parse::<u32>().ok()?;
            if !(1..=50).contains(&major) {
                return None;
            }
            let prefix = base[..start].trim_end_matches(['-', '_', '.']);
            if prefix.is_empty() {
                return None;
            }
            return Some((with_vendor(prefix), major));
        }
        i += 1;
    }
    None
}

fn curate_recent_models(
    records: Vec<RawModelRecord>,
    max_models: usize,
    now_ts: i64,
) -> (Vec<AiModelInfo>, usize, usize) {
    let total_fetched = records.len();
    let limit = max_models.clamp(1, 20);

    struct Ranked {
        id: String,
        label: String,
        owned_by: Option<String>,
        has_api_created: bool,
        effective_ts: Option<i64>,
        version: [u32; 3],
        series_major: Option<(String, u32)>,
        is_snapshot: bool,
        thinking_meta: Option<ModelThinkingCapability>,
    }

    let mut by_family: HashMap<String, Ranked> = HashMap::new();

    for rec in records {
        if rec.explicitly_deprecated || !rec.supports_chat || is_non_chat_or_retired_id(&rec.id) {
            continue;
        }
        let has_api_created = rec.created.is_some();
        let embedded_ts = extract_embedded_date_ts(&rec.id);
        let effective_ts = match (rec.created, embedded_ts) {
            (Some(c), Some(e)) => Some(c.max(e)),
            (Some(c), None) => Some(c),
            (None, Some(e)) => Some(e),
            (None, None) => None,
        };
        let (family, is_snapshot) = snapshot_family_key(&rec.id);
        let version = extract_version_tuple(&family);
        let series_major = extract_series_and_major(&family);

        let candidate = Ranked {
            id: rec.id,
            label: rec.label,
            owned_by: rec.owned_by,
            has_api_created,
            effective_ts,
            version,
            series_major,
            is_snapshot,
            thinking_meta: rec.thinking_meta,
        };

        if let Some(existing) = by_family.get_mut(&family) {
            let best_ts = match (existing.effective_ts, candidate.effective_ts) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (a, b) => a.or(b),
            };
            let merged_api_created = existing.has_api_created || candidate.has_api_created;
            let merged_thinking = existing
                .thinking_meta
                .clone()
                .or_else(|| candidate.thinking_meta.clone());
            let replace = match (existing.is_snapshot, candidate.is_snapshot) {
                (true, false) => true,  // Prefer clean rolling alias over dated snapshot
                (false, true) => false, // Keep rolling alias, only propagate newest timestamp
                _ => {
                    (candidate.effective_ts.unwrap_or(0), &candidate.id)
                        > (existing.effective_ts.unwrap_or(0), &existing.id)
                }
            };
            if replace {
                *existing = candidate;
            }
            existing.effective_ts = best_ts;
            existing.has_api_created = merged_api_created;
            if existing.thinking_meta.is_none() {
                existing.thinking_meta = merged_thinking;
            }
        } else {
            by_family.insert(family, candidate);
        }
    }

    let mut ranked: Vec<Ranked> = by_family.into_values().collect();

    // 1. Automatic per-series major-version window: keep current generation and at most 1 prior generation
    //    (e.g. if M4 exists, keep M4 & M3.x and drop M2.x/M1.x automatically; unversioned aliases stay).
    let mut max_major_by_series: HashMap<String, u32> = HashMap::new();
    for item in &ranked {
        if let Some((ref series, major)) = item.series_major {
            let entry = max_major_by_series.entry(series.clone()).or_insert(0);
            if major > *entry {
                *entry = major;
            }
        }
    }
    let mut current_gen_count: HashMap<String, usize> = HashMap::new();
    for item in &ranked {
        if let Some((ref series, major)) = item.series_major {
            if max_major_by_series.get(series).copied() == Some(major) {
                *current_gen_count.entry(series.clone()).or_insert(0) += 1;
            }
        }
    }
    let newest_ts = ranked.iter().filter_map(|r| r.effective_ts).max();

    ranked.retain(|item| {
        let Some((ref series, major)) = item.series_major else {
            return true;
        };
        let Some(&max_major) = max_major_by_series.get(series) else {
            return true;
        };
        if major + 1 < max_major {
            return false;
        }
        // If the newest generation already has >= 3 variants, drop previous-gen models older than 180d.
        if major + 1 == max_major && current_gen_count.get(series).copied().unwrap_or(0) >= 3 {
            if let (Some(ts), Some(newest)) = (item.effective_ts, newest_ts) {
                if newest - ts > 180 * SECONDS_PER_DAY {
                    return false;
                }
            }
        }
        true
    });

    // 2. Relative recency window: avoid padding dropdown with stale releases when fresh models exist.
    if let Some(newest) = ranked.iter().filter_map(|r| r.effective_ts).max() {
        let tight_cutoff = newest - RECENCY_TIGHT_DAYS * SECONDS_PER_DAY;
        let loose_cutoff = newest - RECENCY_LOOSE_DAYS * SECONDS_PER_DAY;
        let tight_count = ranked
            .iter()
            .filter(|r| r.effective_ts.is_some_and(|ts| ts >= tight_cutoff))
            .count();
        let loose_count = ranked
            .iter()
            .filter(|r| r.effective_ts.is_some_and(|ts| ts >= loose_cutoff))
            .count();

        if tight_count >= 3 {
            ranked.retain(|r| r.effective_ts.is_none_or(|ts| ts >= tight_cutoff));
        } else if loose_count >= 2 {
            ranked.retain(|r| r.effective_ts.is_none_or(|ts| ts >= loose_cutoff));
        }
    }

    // 3. Absolute staleness safety net: when >= 2 active models shipped within 1 year of today,
    //    drop remnants older than 18 months (even across different naming prefixes).
    let fresh_now_count = ranked
        .iter()
        .filter(|r| {
            r.effective_ts
                .is_some_and(|ts| now_ts.saturating_sub(ts) <= RECENCY_LOOSE_DAYS * SECONDS_PER_DAY)
        })
        .count();
    if fresh_now_count >= 2 {
        let abs_cutoff = now_ts - ABSOLUTE_STALE_DAYS * SECONDS_PER_DAY;
        ranked.retain(|r| r.effective_ts.is_none_or(|ts| ts >= abs_cutoff));
    }

    let api_created_count = ranked.iter().filter(|r| r.has_api_created).count();
    let sort_by_timestamp_first = api_created_count * 2 >= ranked.len() && api_created_count > 0;

    ranked.sort_by(|a, b| {
        if sort_by_timestamp_first {
            b.effective_ts
                .unwrap_or(0)
                .cmp(&a.effective_ts.unwrap_or(0))
                .then_with(|| b.version.cmp(&a.version))
                .then_with(|| a.is_snapshot.cmp(&b.is_snapshot))
                .then_with(|| b.id.cmp(&a.id))
        } else {
            b.version
                .cmp(&a.version)
                .then_with(|| {
                    b.effective_ts
                        .unwrap_or(0)
                        .cmp(&a.effective_ts.unwrap_or(0))
                })
                .then_with(|| a.is_snapshot.cmp(&b.is_snapshot))
                .then_with(|| b.id.cmp(&a.id))
        }
    });

    ranked.truncate(limit);

    let models: Vec<AiModelInfo> = ranked
        .into_iter()
        .map(|r| AiModelInfo {
            id: r.id,
            label: r.label,
            owned_by: r.owned_by,
            release_date: r.effective_ts.and_then(format_unix_date),
            created: r.effective_ts,
            thinking: r.thinking_meta,
        })
        .collect();

    let filtered_out = total_fetched.saturating_sub(models.len());
    (models, total_fetched, filtered_out)
}

fn extract_api_error_message_from_value(val: &serde_json::Value) -> Option<String> {
    let base_resp_msg = val.get("base_resp").and_then(|br| {
        let code = br.get("status_code").and_then(|c| c.as_i64()).unwrap_or(0);
        if code != 0 {
            br.get("status_msg").and_then(|m| m.as_str())
        } else {
            None
        }
    });
    let msg = val
        .get("error")
        .and_then(|e| {
            e.get("message")
                .and_then(|m| m.as_str())
                .or_else(|| e.as_str())
        })
        .or_else(|| val.get("message").and_then(|m| m.as_str()))
        .or(base_resp_msg)?
        .trim();
    if msg.is_empty() {
        return None;
    }
    let short: String = msg.chars().take(140).collect();
    Some(short)
}

fn extract_api_error_message(body: &[u8]) -> Option<String> {
    let val: serde_json::Value = serde_json::from_slice(body).ok()?;
    extract_api_error_message_from_value(&val)
}

fn extract_choice_text(json: &serde_json::Value) -> Result<(String, Option<String>), String> {
    let choice = json
        .get("choices")
        .and_then(|c| c.as_array())
        .and_then(|arr| arr.first());
    let Some(choice) = choice else {
        if let Some(msg) = extract_api_error_message_from_value(json) {
            return Err(format!("模型 API 返回错误: {msg}"));
        }
        return Err("API 未返回分析内容，请检查模型设置".into());
    };
    let finish_reason = choice
        .get("finish_reason")
        .and_then(|v| v.as_str())
        .map(str::to_string);

    let msg_content = choice.get("message").and_then(|m| m.get("content"));
    let text = match msg_content {
        Some(serde_json::Value::String(s)) => s.clone(),
        Some(serde_json::Value::Array(parts)) => {
            let mut joined = String::new();
            for part in parts {
                let kind = part.get("type").and_then(|v| v.as_str()).unwrap_or("");
                if matches!(kind, "thinking" | "reasoning" | "thought") {
                    continue;
                }
                if let Some(t) = part
                    .get("text")
                    .or_else(|| part.get("content"))
                    .and_then(|v| v.as_str())
                {
                    if !joined.is_empty() && !t.is_empty() {
                        joined.push('\n');
                    }
                    joined.push_str(t);
                }
            }
            joined
        }
        _ => choice
            .get("text")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string(),
    };

    if text.trim().is_empty() {
        let has_reasoning = choice
            .get("message")
            .and_then(|m| {
                m.get("reasoning_content")
                    .or_else(|| m.get("reasoning"))
                    .or_else(|| m.get("reasoning_details"))
            })
            .is_some();
        if has_reasoning || finish_reason.as_deref() == Some("length") {
            return Err("模型思考过程过长导致输出截断，请重试或换用快速模型".into());
        }
        return Err("API 未返回分析内容，请检查模型设置".into());
    }

    Ok((text, finish_reason))
}

#[tauri::command]
pub async fn fetch_ai_models(request: FetchModelsRequest) -> Result<FetchModelsResponse, String> {
    let api_key = request.api_key.trim().to_string();
    validate_api_key(&api_key)?;
    let endpoint = parse_https_endpoint(&request.endpoint)?;
    let max_models = request.max_models.unwrap_or(DEFAULT_MAX_MODELS);
    let candidates = build_model_probe_candidates(&endpoint);

    tauri::async_runtime::spawn_blocking(move || {
        let now_ts = Utc::now().timestamp();
        let mut last_err = String::from("未能识别可用的模型列表接口");

        for cand in candidates {
            let resp = send_https(
                "GET",
                &cand.models_url,
                &api_key,
                cand.auth,
                None,
                MAX_MODELS_RESPONSE_BYTES,
            )?;

            if (200..300).contains(&resp.status) {
                let json: serde_json::Value = serde_json::from_slice(&resp.body)
                    .map_err(|_| format!("接口 {} 返回了无效的 JSON", cand.api_version))?;
                let raw = parse_models_payload(&json, now_ts)?;
                let (mut models, total_fetched, filtered_out) =
                    curate_recent_models(raw, max_models, now_ts);
                let host = cand.models_url.host_str().unwrap_or_default();
                for m in &mut models {
                    m.thinking = Some(resolve_thinking_capability(host, &m.id, m.thinking.take()));
                }
                if models.is_empty() {
                    return Err(format!(
                        "API 版本 {} 校验通过（共返回 {total_fetched} 个模型），但均已被识别为已下线或非对话模型",
                        cand.api_version
                    ));
                }
                return Ok(FetchModelsResponse {
                    api_version: cand.api_version,
                    resolved_base_url: cand.resolved_base_url,
                    checked_url: cand.models_url.to_string(),
                    total_fetched,
                    filtered_out,
                    models,
                });
            }

            let detail = extract_api_error_message(&resp.body);
            if resp.status == 401 || resp.status == 403 {
                return Err(match detail {
                    Some(msg) => format!("API Key 校验失败 (HTTP {}): {msg}", resp.status),
                    None => format!("API Key 无效或无访问权限 (HTTP {})", resp.status),
                });
            }

            last_err = match detail {
                Some(msg) => format!(
                    "尝试 {} 返回 HTTP {}: {msg}",
                    cand.api_version, resp.status
                ),
                None => format!("尝试 {} 返回 HTTP {}", cand.api_version, resp.status),
            };

            // Only fall through to alternate API versions on path/method mismatches.
            if !matches!(resp.status, 400 | 404 | 405 | 501) {
                return Err(last_err);
            }
        }

        Err(format!("API 版本校验失败：{last_err}"))
    })
    .await
    .map_err(|e| e.to_string())?
}

fn sanitize_path_segment_for_ai(seg: &str) -> String {
    let trimmed = seg.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.contains('@') {
        return "<account>".to_string();
    }
    let hex_dash = trimmed
        .chars()
        .all(|c| c.is_ascii_hexdigit() || c == '-' || c == '_');
    if trimmed.len() >= 20 && hex_dash && trimmed.chars().any(|c| c.is_ascii_digit()) {
        return "<id>".to_string();
    }
    trimmed.chars().take(48).collect()
}

/// Converts a local Windows directory path into a strictly anonymized template path
/// (never containing the OS username or personal project folder hierarchy) plus a location class.
fn sanitize_folder_path_for_ai(raw_path: &str) -> (String, String) {
    let cleaned = raw_path
        .trim()
        .strip_prefix(r"\\?\")
        .unwrap_or(raw_path.trim())
        .replace('/', "\\");
    let parts: Vec<&str> = cleaned.split('\\').filter(|s| !s.is_empty()).collect();
    if parts.is_empty() {
        return ("<unknown>".to_string(), "other".to_string());
    }
    let rest_start = usize::from(parts[0].ends_with(':'));
    let segs = &parts[rest_start..];
    if segs.is_empty() {
        return ("<DRIVE>".to_string(), "other".to_string());
    }

    let join_tail = |slice: &[&str], limit: usize| -> String {
        let mut out: Vec<String> = slice
            .iter()
            .copied()
            .take(limit)
            .map(sanitize_path_segment_for_ai)
            .filter(|s| !s.is_empty())
            .collect();
        if slice.len() > limit {
            if let Some(last) = slice.last().copied().map(sanitize_path_segment_for_ai) {
                if !last.is_empty() && out.last() != Some(&last) {
                    out.push("...".to_string());
                    out.push(last);
                }
            }
        }
        out.join("\\")
    };

    if segs[0].eq_ignore_ascii_case("users") && segs.len() >= 3 {
        if segs.len() >= 5 && segs[2].eq_ignore_ascii_case("appdata") {
            let (prefix, kind) = if segs[3].eq_ignore_ascii_case("local") {
                ("%LOCALAPPDATA%", "appdata_local")
            } else if segs[3].eq_ignore_ascii_case("roaming") {
                ("%APPDATA%", "appdata_roaming")
            } else if segs[3].eq_ignore_ascii_case("locallow") {
                ("%LOCALAPPDATA%Low", "appdata_locallow")
            } else {
                ("%USERPROFILE%\\AppData", "appdata_other")
            };
            let tail = join_tail(&segs[4..], 4);
            return (format!("{prefix}\\{tail}"), kind.to_string());
        }
        if segs[2].starts_with('.') && segs[2].len() > 1 {
            let tail = join_tail(&segs[2..], 4);
            return (format!("%USERPROFILE%\\{tail}"), "user_dot_dir".to_string());
        }
        let tail_start = segs.len().saturating_sub(2);
        let tail = join_tail(&segs[tail_start..], 2);
        return (
            format!("%USERPROFILE%\\...\\{tail}"),
            "user_other".to_string(),
        );
    }

    if segs[0].eq_ignore_ascii_case("programdata") && segs.len() >= 2 {
        let tail = join_tail(&segs[1..], 4);
        return (format!("%PROGRAMDATA%\\{tail}"), "programdata".to_string());
    }

    let tail_start = segs.len().saturating_sub(2);
    let tail = join_tail(&segs[tail_start..], 2);
    (format!("<DRIVE>\\...\\{tail}"), "other_drive".to_string())
}

fn is_cloud_or_reparse_meta(meta: &std::fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
        const FILE_ATTRIBUTE_OFFLINE: u32 = 0x0000_1000;
        const FILE_ATTRIBUTE_RECALL_ON_OPEN: u32 = 0x0004_0000;
        const FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;
        let attrs = meta.file_attributes();
        if (attrs
            & (FILE_ATTRIBUTE_REPARSE_POINT
                | FILE_ATTRIBUTE_OFFLINE
                | FILE_ATTRIBUTE_RECALL_ON_OPEN
                | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS))
            != 0
        {
            return true;
        }
    }
    false
}

fn probe_file_locked_readonly(path: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        match std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(path)
        {
            Ok(_) => false,
            Err(err) => err.raw_os_error() == Some(32) || err.raw_os_error() == Some(33),
        }
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        false
    }
}

fn inspect_folder_ai_metadata_local(path: &Path) -> ObservedFolderAiMeta {
    const MAX_DEPTH: u32 = 6;
    const MAX_FILES: u64 = 4_000;
    const MAX_DIRS: u64 = 500;
    const DB_EXTS: &[&str] = &[
        "db", "sqlite", "sqlite3", "ldb", "mdb", "accdb", "pst", "ost", "ibd", "wal", "shm",
    ];
    const SECRET_EXTS: &[&str] = &["env", "key", "pem", "pfx", "p12", "kdbx", "crt", "jks"];
    const CONFIG_EXTS: &[&str] = &["json", "yaml", "yml", "toml", "ini", "cfg", "conf"];
    const CACHE_NOISE_JSON: &[&str] = &[
        "index.json",
        "manifest.json",
        "metadata.json",
        "cache.json",
        "stats.json",
        "version.json",
    ];
    const SENSITIVE_NAMES: &[&str] = &[
        "cookies",
        "login data",
        "web data",
        "bookmarks",
        "history",
        "credentials",
        "wallet",
        "id_rsa",
        "id_ed25519",
    ];
    const EXEC_EXTS: &[&str] = &["exe", "dll", "sys", "msi", "ocx", "asar", "pyd"];
    const USER_DOC_EXTS: &[&str] = &[
        "docx", "doc", "xlsx", "xls", "pptx", "ppt", "pdf", "psd", "ai", "dwg", "fig", "sketch",
        "mp4", "mov", "mkv", "mp3", "wav", "flac", "jpg", "jpeg", "png", "heic", "rs", "py", "ts",
        "tsx", "js", "go", "java", "cpp", "c", "cs", "vue",
    ];

    let (sanitized_path, location_kind) = sanitize_folder_path_for_ai(&path.to_string_lossy());
    let mut meta = ObservedFolderAiMeta {
        sanitized_path,
        location_kind,
        ..ObservedFolderAiMeta::default()
    };

    let Ok(root_md) = std::fs::symlink_metadata(path) else {
        return meta;
    };
    if is_cloud_or_reparse_meta(&root_md) {
        return meta;
    }

    let now = std::time::SystemTime::now();
    if root_md.is_file() {
        let len = root_md.len();
        meta.sampled_files = 1;
        meta.sampled_size_mib = ((len as f64 / 1_048_576.0) * 10.0).round() / 10.0;
        if len > 0 {
            meta.largest_file_mib = Some(meta.sampled_size_mib);
        }
        if let Ok(mtime) = root_md.modified() {
            let days = now.duration_since(mtime).unwrap_or_default().as_secs() / 86_400;
            meta.newest_age_days = Some(days);
            meta.oldest_age_days = Some(days);
        }
        let file_name_lower = path
            .file_name()
            .map(|n| n.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        let ext_lower = Path::new(&file_name_lower)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_string();
        let ext_key = if ext_lower.is_empty() {
            "(no ext)".to_string()
        } else {
            format!(".{ext_lower}")
        };
        let mib = len as f64 / 1_048_576.0;
        meta.top_extensions.push(if mib >= 0.1 {
            format!("{ext_key} ({mib:.1} MiB, 1)")
        } else {
            format!("{ext_key} (<0.1 MiB, 1)")
        });
        meta.has_db_files = DB_EXTS.contains(&ext_lower.as_str());
        meta.has_config_or_cred = SECRET_EXTS.contains(&ext_lower.as_str())
            || SENSITIVE_NAMES.iter().any(|s| {
                file_name_lower == *s
                    || file_name_lower
                        .strip_prefix(*s)
                        .is_some_and(|rest| rest.starts_with('.'))
            })
            || (CONFIG_EXTS.contains(&ext_lower.as_str())
                && !CACHE_NOISE_JSON.contains(&file_name_lower.as_str()));
        meta.has_executables = EXEC_EXTS.contains(&ext_lower.as_str());
        meta.has_user_docs = USER_DOC_EXTS.contains(&ext_lower.as_str());
        meta.has_locked_sample = len > 0 && probe_file_locked_readonly(path);
        return meta;
    }
    if !root_md.is_dir() {
        return meta;
    }
    let mut stack: Vec<(PathBuf, u32)> = vec![(path.to_path_buf(), 0)];
    let mut ext_stats: HashMap<String, (u64, u64)> = HashMap::new();
    let mut sampled_bytes: u64 = 0;
    let mut largest_bytes: u64 = 0;
    let mut newest_mtime: Option<std::time::SystemTime> = None;
    let mut oldest_mtime: Option<std::time::SystemTime> = None;
    let mut lock_candidates: Vec<(u64, PathBuf)> = Vec::new();

    while let Some((dir, depth)) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            let Ok(md) = entry.metadata() else {
                continue;
            };
            if is_cloud_or_reparse_meta(&md) {
                continue;
            }
            if md.is_dir() {
                meta.nested_dir_count += 1;
                if depth < MAX_DEPTH && meta.nested_dir_count <= MAX_DIRS {
                    stack.push((entry.path(), depth + 1));
                } else {
                    meta.truncated = true;
                }
                continue;
            }
            if !md.is_file() {
                continue;
            }
            if meta.sampled_files >= MAX_FILES {
                meta.truncated = true;
                break;
            }

            meta.sampled_files += 1;
            let len = md.len();
            sampled_bytes = sampled_bytes.saturating_add(len);
            if len > largest_bytes {
                largest_bytes = len;
            }
            if let Ok(mtime) = md.modified() {
                newest_mtime = Some(match newest_mtime {
                    Some(prev) if prev >= mtime => prev,
                    _ => mtime,
                });
                oldest_mtime = Some(match oldest_mtime {
                    Some(prev) if prev <= mtime => prev,
                    _ => mtime,
                });
            }

            let file_name_lower = entry.file_name().to_string_lossy().to_ascii_lowercase();
            let ext_lower = Path::new(&file_name_lower)
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_string();
            let ext_key = if ext_lower.is_empty() {
                "(no ext)".to_string()
            } else {
                format!(".{ext_lower}")
            };
            let stat = ext_stats.entry(ext_key).or_insert((0, 0));
            stat.0 = stat.0.saturating_add(len);
            stat.1 += 1;

            if DB_EXTS.contains(&ext_lower.as_str()) {
                meta.has_db_files = true;
            }
            if SECRET_EXTS.contains(&ext_lower.as_str())
                || SENSITIVE_NAMES.iter().any(|s| {
                    file_name_lower == *s
                        || file_name_lower
                            .strip_prefix(*s)
                            .is_some_and(|rest| rest.starts_with('.'))
                })
                || (CONFIG_EXTS.contains(&ext_lower.as_str())
                    && !CACHE_NOISE_JSON.contains(&file_name_lower.as_str()))
            {
                meta.has_config_or_cred = true;
            }
            if EXEC_EXTS.contains(&ext_lower.as_str()) {
                meta.has_executables = true;
            }
            if USER_DOC_EXTS.contains(&ext_lower.as_str()) {
                meta.has_user_docs = true;
            }

            if len > 0 {
                if lock_candidates.len() < 4 {
                    lock_candidates.push((len, entry.path()));
                } else if let Some((min_idx, min_len)) = lock_candidates
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, (sz, _))| *sz)
                    .map(|(idx, (sz, _))| (idx, *sz))
                {
                    if len > min_len {
                        lock_candidates[min_idx] = (len, entry.path());
                    }
                }
            }
        }
        if meta.sampled_files >= MAX_FILES {
            break;
        }
    }

    meta.sampled_size_mib = ((sampled_bytes as f64 / 1_048_576.0) * 10.0).round() / 10.0;
    if largest_bytes > 0 {
        meta.largest_file_mib = Some(((largest_bytes as f64 / 1_048_576.0) * 10.0).round() / 10.0);
    }
    meta.newest_age_days =
        newest_mtime.map(|t| now.duration_since(t).unwrap_or_default().as_secs() / 86_400);
    meta.oldest_age_days =
        oldest_mtime.map(|t| now.duration_since(t).unwrap_or_default().as_secs() / 86_400);

    let mut ranked: Vec<(String, u64, u64)> = ext_stats
        .into_iter()
        .map(|(ext, (bytes, count))| (ext, bytes, count))
        .collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.2.cmp(&a.2)));
    meta.top_extensions = ranked
        .into_iter()
        .take(5)
        .map(|(ext, bytes, count)| {
            let mib = bytes as f64 / 1_048_576.0;
            if mib >= 0.1 {
                format!("{ext} ({mib:.1} MiB, {count})")
            } else {
                format!("{ext} (<0.1 MiB, {count})")
            }
        })
        .collect();

    meta.has_locked_sample = lock_candidates
        .iter()
        .any(|(_, candidate)| probe_file_locked_readonly(candidate));

    meta
}

#[tauri::command]
pub async fn inspect_observed_folders_metadata(
    paths: Vec<String>,
) -> Result<Vec<ObservedFolderAiMeta>, String> {
    let paths: Vec<String> = paths.into_iter().take(12).collect();
    tauri::async_runtime::spawn_blocking(move || {
        paths
            .into_iter()
            .map(|p| inspect_folder_ai_metadata_local(Path::new(&p)))
            .collect()
    })
    .await
    .map_err(|e| e.to_string())
}

fn is_reasoning_or_thinking_model(model: &str) -> bool {
    let base = model
        .trim()
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    is_minimax_deep_reasoning_model(&base)
        || base.starts_with("minimax-m")
        || base == "deepseek-reasoner"
        || starts_with_model_token(&base, "deepseek-r1")
        || starts_with_model_token(&base, "qwen3")
        || starts_with_model_token(&base, "qwq")
        || starts_with_model_token(&base, "glm-z1")
        || starts_with_model_token(&base, "glm-4.5")
        || starts_with_model_token(&base, "glm-4.7")
        || starts_with_model_token(&base, "glm-5")
        || starts_with_model_token(&base, "kimi-k2")
        || starts_with_model_token(&base, "gpt-5")
        || starts_with_model_token(&base, "gemini-2.5")
        || starts_with_model_token(&base, "gemini-3")
        || base == "o1"
        || base.starts_with("o1-")
        || base == "o3"
        || base.starts_with("o3-")
        || base == "o4-mini"
        || base.starts_with("o4-mini-")
        || base.contains("thinking")
        || base.contains("reasoner")
}

fn send_structured_json_completion<T, F>(
    endpoint: &Url,
    api_key: &str,
    model_trimmed: &str,
    system_prompt: &str,
    user_content: &str,
    expected_count: usize,
    parse_fn: F,
) -> Result<Vec<T>, String>
where
    F: Fn(&str, Option<&str>) -> Result<Vec<T>, String>,
{
    let host = endpoint.host_str().unwrap_or_default().to_ascii_lowercase();
    let minimax_model = is_minimax_deep_reasoning_model(model_trimmed)
        || model_trimmed
            .rsplit('/')
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase()
            .starts_with("minimax-m");
    let native_minimax = minimax_model
        && matches!(
            host.as_str(),
            "api.minimax.io" | "api.minimax.cn" | "api.minimaxi.com" | "api.minimax.chat"
        );
    let reasoning_model = is_reasoning_or_thinking_model(model_trimmed);
    let token_param = if native_minimax {
        "max_completion_tokens"
    } else {
        "max_tokens"
    };
    let initial_budget: u64 = if minimax_model || reasoning_model {
        16384
    } else {
        8192
    };

    let primary_system = if minimax_model || reasoning_model {
        format!("{system_prompt} Keep internal reasoning concise and output ONLY the compact JSON.")
    } else {
        system_prompt.to_string()
    };

    let mut base_body = serde_json::json!({
        "model": model_trimmed,
        "messages": [
            { "role": "system", "content": primary_system },
            { "role": "user", "content": user_content }
        ]
    });
    base_body[token_param] = serde_json::json!(initial_budget);
    if !reasoning_model {
        base_body["temperature"] = serde_json::json!(0.2);
    }
    if native_minimax {
        base_body["reasoning_split"] = serde_json::json!(true);
    }

    let mut primary_body = base_body.clone();
    let applied_thinking = if native_minimax {
        primary_body["reasoning_effort"] = serde_json::json!("low");
        Some("low".to_string())
    } else {
        apply_thinking_param(&mut primary_body, &host, model_trimmed, None, None)
    };

    let primary_bytes = serde_json::to_vec(&primary_body).map_err(|e| e.to_string())?;
    let fallback_bytes = if applied_thinking.is_some() {
        Some(serde_json::to_vec(&base_body).map_err(|e| e.to_string())?)
    } else {
        None
    };

    let response_limit = if minimax_model || reasoning_model {
        768 * 1024
    } else {
        MAX_CHAT_RESPONSE_BYTES
    };

    let mut resp = send_https(
        "POST",
        endpoint,
        api_key,
        AuthStyle::Bearer,
        Some(&primary_bytes),
        response_limit,
    )?;
    let mut used_fallback = false;
    if !(200..300).contains(&resp.status) {
        let detail = extract_api_error_message(&resp.body);
        if let Some(ref fb_bytes) = fallback_bytes {
            if is_thinking_param_rejection(resp.status, detail.as_deref()) {
                resp = send_https(
                    "POST",
                    endpoint,
                    api_key,
                    AuthStyle::Bearer,
                    Some(fb_bytes),
                    response_limit,
                )?;
                used_fallback = true;
            }
        }
    }
    if !(200..300).contains(&resp.status) {
        return Err(match extract_api_error_message(&resp.body) {
            Some(msg) => format!("模型 API 返回 HTTP {}: {msg}", resp.status),
            None => format!(
                "模型 API 返回 HTTP {}，请检查地址、密钥、模型及账户额度",
                resp.status
            ),
        });
    }

    let parse_response = |value: &serde_json::Value| -> (Result<Vec<T>, String>, bool) {
        match extract_choice_text(value) {
            Ok((content, finish_reason)) => {
                let (_, had_unclosed_think) = strip_thinking_blocks(&content);
                let hit_limit = workspace_completion_hit_limit(value) || had_unclosed_think;
                (parse_fn(&content, finish_reason.as_deref()), hit_limit)
            }
            Err(err) => {
                let hit_limit =
                    workspace_completion_hit_limit(value) || err.contains("思考过程过长");
                (Err(err), hit_limit)
            }
        }
    };

    let json: serde_json::Value =
        serde_json::from_slice(&resp.body).map_err(|_| "API 返回了无效的 JSON")?;
    let (first_attempt, truncated) = parse_response(&json);
    let first_complete = first_attempt
        .as_ref()
        .is_ok_and(|items| items.len() >= expected_count);
    if !truncated || first_complete {
        return first_attempt;
    }

    // Retry once with a larger completion budget and an explicit brevity instruction so
    // thinking models finish reasoning and emit the complete compact JSON cleanly.
    let mut retry_body = if used_fallback {
        base_body
    } else {
        primary_body
    };
    let retry_budget: u64 = if minimax_model || reasoning_model {
        24576
    } else {
        16384
    };
    retry_body[token_param] = serde_json::json!(retry_budget);
    if native_minimax || retry_body.get("reasoning_effort").is_some() {
        retry_body["reasoning_effort"] = serde_json::json!("low");
    }
    if let Some(msgs) = retry_body
        .get_mut("messages")
        .and_then(|v| v.as_array_mut())
    {
        if let Some(sys) = msgs.first_mut().and_then(|v| v.as_object_mut()) {
            sys.insert(
                "content".to_string(),
                serde_json::json!(format!(
                    "{system_prompt} Keep internal reasoning ultra-brief (under 150 words) and output ONLY the compact JSON immediately."
                )),
            );
        }
    }
    let retry_bytes = serde_json::to_vec(&retry_body).map_err(|e| e.to_string())?;
    let retry_resp = send_https(
        "POST",
        endpoint,
        api_key,
        AuthStyle::Bearer,
        Some(&retry_bytes),
        response_limit,
    )?;
    if !(200..300).contains(&retry_resp.status) {
        return first_attempt;
    }
    let retry_json: serde_json::Value = match serde_json::from_slice(&retry_resp.body) {
        Ok(val) => val,
        Err(_) => return first_attempt,
    };
    let (retry_attempt, _) = parse_response(&retry_json);
    match (first_attempt, retry_attempt) {
        (Ok(first), Ok(retry)) => Ok(if retry.len() >= first.len() {
            retry
        } else {
            first
        }),
        (Err(_), Ok(retry)) => Ok(retry),
        (Ok(first), Err(_)) => Ok(first),
        (Err(_), Err(err)) => Err(err),
    }
}

#[tauri::command]
pub async fn review_cleanup_folders(
    request: CleanupReviewRequest,
) -> Result<Vec<FolderAdvice>, String> {
    if request.items.is_empty()
        || request.items.len() > 12
        || request.model.trim().is_empty()
        || request.model.len() > 160
        || validate_api_key(request.api_key.trim()).is_err()
    {
        return Err("请检查模型、API Key 和待分析的目录".into());
    }
    let mut endpoint = parse_https_endpoint(&request.endpoint)?;
    let path = endpoint.path().trim_end_matches('/');
    if !path.ends_with("/chat/completions") {
        let base = path
            .strip_suffix("/models")
            .unwrap_or(path)
            .trim_end_matches('/');
        endpoint.set_path(&format!("{base}/chat/completions"));
    }
    let lang = if request.language == "zh" {
        "Simplified Chinese"
    } else {
        "English"
    };
    let system_prompt = format!(
        "You are a Windows storage risk analyst inside CleanDisk. \
         Each item provides anonymized local telemetry: \
         `sanitized_path`, `signal`, `location_kind`, `size_mib`, `files`, `top_extensions`, \
         `newest_age_days`, `oldest_age_days`, `largest_file_mib`, `nested_dir_count`, and safety flags \
         (`has_db_files`, `has_config_or_cred`, `has_executables`, `has_user_docs`, `has_locked_sample`). \
         Deliver an ultra-concise, technical verdict in {lang}: \
         - \"clean\": Regenerable logs/crash dumps/caches in AppData/dot-dir/ProgramData with all 4 safety flags false. Cite extension/age; if `has_locked_sample` or `newest_age_days==0`, note close app or Quarantine. \
         - \"review\": Mixed extensions, non-trivial config, outside standard cache roots, or redownload cost. State exact risk. \
         - \"keep\": Databases (`has_db_files`), credentials/settings (`has_config_or_cred`), binaries (`has_executables`), or user docs/code (`has_user_docs`). \
         Style rules: Telegraphic technical wording only; NO filler, NO vague disclaimers, NO shell commands. \
         `advice` MUST be 1 crisp clause (<=36 Chinese chars or <=16 English words). \
         Return ONLY valid JSON: {{\"items\":[{{\"id\":0,\"verdict\":\"clean|review|keep\",\"advice\":\"...\"}}]}}."
    );
    let user_content = serde_json::to_string(&request.items).map_err(|e| e.to_string())?;
    let ids: HashSet<_> = request.items.iter().map(|item| item.id).collect();
    let api_key = request.api_key.trim().to_string();
    let model_trimmed = request.model.trim().to_string();

    let expected_count = ids.len();
    tauri::async_runtime::spawn_blocking(move || {
        send_structured_json_completion(
            &endpoint,
            &api_key,
            &model_trimmed,
            &system_prompt,
            &user_content,
            expected_count,
            |content, finish_reason| parse_folder_advice_content(content, &ids, finish_reason),
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn assess_cleanup_candidates(
    request: CandidateImpactRequest,
) -> Result<Vec<CandidateImpactAssessment>, String> {
    if request.items.is_empty()
        || request.items.len() > 12
        || request.model.trim().is_empty()
        || request.model.len() > 160
        || validate_api_key(request.api_key.trim()).is_err()
    {
        return Err("请检查模型、API Key 和待评估的清理项目".into());
    }
    let mut endpoint = parse_https_endpoint(&request.endpoint)?;
    let path = endpoint.path().trim_end_matches('/');
    if !path.ends_with("/chat/completions") {
        let base = path
            .strip_suffix("/models")
            .unwrap_or(path)
            .trim_end_matches('/');
        endpoint.set_path(&format!("{base}/chat/completions"));
    }
    let lang = if request.language == "zh" {
        "Simplified Chinese"
    } else {
        "English"
    };
    let system_prompt = format!(
        "You are a precision Windows storage risk analyst inside CleanDisk. \
         Each item provides rule metadata (`rule_id`, `name`, `description`, `tier`, `category`, `action`, \
         `rebuild_cost`, `size_mib`, `files`, `dir_count`, `min_age_days`, `need_admin`, `required_closed_processes`) \
         plus anonymized filesystem telemetry in `sample_folders` (`sanitized_path`, `top_extensions`, `newest_age_days`, \
         `has_db_files`, `has_config_or_cred`, `has_executables`, `has_user_docs`, `has_locked_sample`). \
         Output crisp, scannable engineering assessments in {lang}: \
         - `verdict`: \
           * \"safe_clean\": Regenerable cache/logs/build output; no user data/config/DB risk. \
           * \"clean_with_caution\": Cleanable with trade-offs (`rebuild_cost=redownload`/`lossy`, active lock, UAC, or rebuild time). \
           * \"use_special_tool\": Never direct-delete (`os_api`/`in_app_guide_only`/`relocate_recommend`, e.g. DISM, VHDX compact, dehydrate, relocate). \
           * \"prefer_keep\": Telemetry shows DBs (`has_db_files`), credentials/settings (`has_config_or_cred`), active binaries, or user files/models. \
         - Strict length limits (telegraphic professional style, ZERO filler or boilerplate, NO shell commands): \
           * `impact`: <=36 Chinese chars (<=16 English words). Exact technical impact & what stays intact. \
           * `recovery`: <=16 Chinese chars (<=8 English words). E.g. '自动重建' / '下次构建联网重拉' / '不可恢复'. \
           * `recommendation`: <=28 Chinese chars (<=12 English words). Direct next step (e.g. close process, Quarantine, DISM, keep). \
         Return ONLY valid JSON: {{\"items\":[{{\"id\":0,\"verdict\":\"safe_clean|clean_with_caution|use_special_tool|prefer_keep\",\"impact\":\"...\",\"recovery\":\"...\",\"recommendation\":\"...\"}}]}}."
    );
    let user_content = serde_json::to_string(&request.items).map_err(|e| e.to_string())?;
    let ids: HashSet<_> = request.items.iter().map(|item| item.id).collect();
    let api_key = request.api_key.trim().to_string();
    let model_trimmed = request.model.trim().to_string();

    let expected_count = ids.len();
    tauri::async_runtime::spawn_blocking(move || {
        send_structured_json_completion(
            &endpoint,
            &api_key,
            &model_trimmed,
            &system_prompt,
            &user_content,
            expected_count,
            |content, finish_reason| parse_candidate_impact_content(content, &ids, finish_reason),
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

fn looks_like_ipv4(core: &str) -> bool {
    let mut parts = core.split('.');
    let mut count = 0;
    for part in &mut parts {
        if part.is_empty() || part.len() > 3 || part.parse::<u8>().is_err() {
            return false;
        }
        count += 1;
    }
    count == 4
}

fn looks_like_mac(core: &str) -> bool {
    let sep = if core.contains(':') {
        ':'
    } else if core.contains('-') {
        '-'
    } else {
        return false;
    };
    let parts: Vec<&str> = core.split(sep).collect();
    parts.len() == 6
        && parts
            .iter()
            .all(|p| p.len() == 2 && p.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn looks_like_email(core: &str) -> bool {
    let Some((local, domain)) = core.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && !domain.is_empty()
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
        && local
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'+'))
        && domain
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
}

fn contains_windows_drive_path(token: &str) -> bool {
    let bytes = token.as_bytes();
    for i in 0..bytes.len().saturating_sub(2) {
        if bytes[i].is_ascii_alphabetic()
            && bytes[i + 1] == b':'
            && (bytes[i + 2] == b'\\' || bytes[i + 2] == b'/')
        {
            return true;
        }
    }
    false
}

fn token_is_sensitive(token: &str) -> bool {
    let lower = token.to_ascii_lowercase();
    if token.contains('\\')
        || lower.contains("://")
        || contains_windows_drive_path(token)
        || lower.contains("/users/")
        || lower.contains("/home/")
        || lower.contains("/var/")
        || lower.contains("/etc/")
        || lower.contains("/root/")
        || lower.starts_with("~/")
    {
        return true;
    }
    let core = token.trim_matches(|c: char| {
        matches!(
            c,
            '(' | ')'
                | '['
                | ']'
                | '{'
                | '}'
                | '"'
                | '\''
                | ','
                | ';'
                | '，'
                | '。'
                | '（'
                | '）'
                | '、'
                | ':'
                | '：'
        )
    });
    if core.is_empty() {
        return false;
    }
    looks_like_ipv4(core) || looks_like_mac(core) || looks_like_email(core)
}

fn redact_secret_ci(input: &str, secret: &str) -> String {
    let secret = secret.trim();
    if secret.is_empty() {
        return input.to_string();
    }
    if !secret.is_ascii() {
        if secret.chars().count() < 2 {
            return input.to_string();
        }
        return input.replace(secret, "[redacted]");
    }
    if secret.len() < 3 {
        return input.to_string();
    }
    let needle = secret.to_ascii_lowercase();
    let lower = input.to_ascii_lowercase();
    if !lower.contains(&needle) {
        return input.to_string();
    }
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0;
    while let Some(rel) = lower[cursor..].find(&needle) {
        let start = cursor + rel;
        let end = start + needle.len();
        let left_ok = start == 0 || !bytes[start - 1].is_ascii_alphanumeric();
        let right_ok = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
        if left_ok && right_ok {
            out.push_str(&input[cursor..start]);
            out.push_str("[redacted]");
            cursor = end;
        } else {
            out.push_str(&input[cursor..end]);
            cursor = end;
        }
    }
    out.push_str(&input[cursor..]);
    out
}

fn sanitize_ai_text(raw: &str, max_chars: usize, secrets: &[String]) -> String {
    let collapsed: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let mut tokens = Vec::new();
    for tok in collapsed.split_whitespace() {
        if token_is_sensitive(tok) {
            if tokens.last().map(String::as_str) != Some("[redacted]") {
                tokens.push("[redacted]".to_string());
            }
        } else {
            tokens.push(tok.to_string());
        }
    }
    let mut text = tokens.join(" ");
    for secret in secrets {
        text = redact_secret_ci(&text, secret);
    }
    let trimmed = text.trim();
    if trimmed.chars().count() > max_chars {
        trimmed.chars().take(max_chars).collect()
    } else {
        trimmed.to_string()
    }
}

fn collect_local_privacy_secrets() -> Vec<String> {
    let mut secrets = Vec::new();
    for var in ["USERNAME", "COMPUTERNAME", "USERDOMAIN"] {
        if let Ok(val) = std::env::var(var) {
            let trimmed = val.trim().to_string();
            if !trimmed.is_empty()
                && !trimmed.eq_ignore_ascii_case("workgroup")
                && !trimmed.eq_ignore_ascii_case("nt authority")
                && !secrets
                    .iter()
                    .any(|s: &String| s.eq_ignore_ascii_case(&trimmed))
            {
                secrets.push(trimmed);
            }
        }
    }
    secrets
}

/// Strips reasoning tags (`<think>...</think>`, `<thought>...</thought>`, `<reasoning>...</reasoning>`)
/// emitted by reasoning models. Uses `to_ascii_lowercase()` so byte indices stay exact UTF-8 boundaries.
fn strip_thinking_blocks(raw: &str) -> (String, bool) {
    let mut text = raw.trim_start_matches('\u{feff}').to_string();
    let mut had_unclosed = false;
    const TAGS: &[(&str, &str)] = &[
        ("<think>", "</think>"),
        ("<thought>", "</thought>"),
        ("<reasoning>", "</reasoning>"),
    ];
    loop {
        let lower = text.to_ascii_lowercase();
        let mut earliest: Option<(usize, &str, &str)> = None;
        for &(open, close) in TAGS {
            if let Some(pos) = lower.find(open) {
                if earliest.is_none_or(|(best, _, _)| pos < best) {
                    earliest = Some((pos, open, close));
                }
            }
        }
        let Some((start, open, close)) = earliest else {
            break;
        };
        let after_open = start + open.len();
        if let Some(rel_end) = lower[after_open..].find(close) {
            let end = after_open + rel_end + close.len();
            text.replace_range(start..end, "\n");
        } else {
            had_unclosed = true;
            text.truncate(start);
            break;
        }
    }
    // Also discard any dangling leading content before an orphan closing tag like `...</think>{json}`
    for &(_, close) in TAGS {
        let lower = text.to_ascii_lowercase();
        if let Some(pos) = lower.rfind(close) {
            text = text[pos + close.len()..].to_string();
        }
    }
    (text.trim().to_string(), had_unclosed)
}

/// Repairs two common minor LLM JSON deviations outside/inside string literals:
/// 1) trailing commas before `}` or `]`, and 2) raw newline/tab control chars inside quotes.
fn repair_relaxed_json(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 16);
    let mut in_string = false;
    let mut escaped = false;
    let chars: Vec<char> = raw.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if in_string {
            if escaped {
                out.push(ch);
                escaped = false;
            } else if ch == '\\' {
                out.push(ch);
                escaped = true;
            } else if ch == '"' {
                out.push(ch);
                in_string = false;
            } else if ch == '\n' {
                out.push_str("\\n");
            } else if ch == '\r' {
                out.push_str("\\r");
            } else if ch == '\t' {
                out.push_str("\\t");
            } else {
                out.push(ch);
            }
            i += 1;
            continue;
        }
        if ch == '"' {
            in_string = true;
            out.push(ch);
            i += 1;
            continue;
        }
        if ch == ',' {
            let mut j = i + 1;
            while j < chars.len() && chars[j].is_whitespace() {
                j += 1;
            }
            if j < chars.len() && matches!(chars[j], '}' | ']') {
                i += 1;
                continue;
            }
        }
        out.push(ch);
        i += 1;
    }
    out
}

fn parse_json_relaxed(candidate: &str) -> Option<serde_json::Value> {
    let trimmed = candidate.trim();
    if trimmed.is_empty() {
        return None;
    }
    serde_json::from_str::<serde_json::Value>(trimmed)
        .ok()
        .or_else(|| {
            let repaired = repair_relaxed_json(trimmed);
            serde_json::from_str::<serde_json::Value>(&repaired).ok()
        })
}

fn collect_balanced_objects(text: &str) -> Vec<&str> {
    let mut objects = Vec::new();
    let mut depth = 0usize;
    let mut start: Option<usize> = None;
    let mut in_string = false;
    let mut escaped = false;

    for (idx, ch) in text.char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '{' => {
                if depth == 0 {
                    start = Some(idx);
                }
                depth += 1;
            }
            '}' if depth > 0 => {
                depth -= 1;
                if depth == 0 {
                    if let Some(s) = start.take() {
                        objects.push(&text[s..=idx]);
                    }
                }
            }
            _ => {}
        }
    }
    objects
}

/// Collects every balanced `{ ... }` slice at any nesting depth so complete item objects
/// inside a tail-truncated outer `{"items":[...` wrapper can still be salvaged.
fn collect_all_balanced_objects(text: &str) -> Vec<&str> {
    let mut objects = Vec::new();
    let mut stack: Vec<usize> = Vec::new();
    let mut in_string = false;
    let mut escaped = false;

    for (idx, ch) in text.char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '{' => stack.push(idx),
            '}' => {
                if let Some(start) = stack.pop() {
                    objects.push(&text[start..=idx]);
                }
            }
            _ => {}
        }
    }
    objects
}

fn extract_json_values(raw: &str) -> Vec<serde_json::Value> {
    let mut values = Vec::new();
    let mut seen_slices: HashSet<&str> = HashSet::new();

    // 1. Prefer explicit fenced code blocks (latest first in case model self-corrected).
    let mut fenced_blocks = Vec::new();
    let mut cursor = 0;
    while let Some(rel) = raw[cursor..].find("```") {
        let fence_start = cursor + rel + 3;
        let body_start = match raw[fence_start..].find('\n') {
            Some(nl) => fence_start + nl + 1,
            None => break,
        };
        if let Some(rel_end) = raw[body_start..].find("```") {
            let block = raw[body_start..body_start + rel_end].trim();
            if !block.is_empty() {
                fenced_blocks.push(block);
            }
            cursor = body_start + rel_end + 3;
        } else {
            let tail = raw[body_start..].trim();
            if !tail.is_empty() {
                fenced_blocks.push(tail);
            }
            break;
        }
    }
    for block in fenced_blocks.into_iter().rev() {
        if seen_slices.insert(block) {
            if let Some(val) = parse_json_relaxed(block) {
                values.push(val);
            } else {
                for obj in collect_balanced_objects(block).into_iter().rev() {
                    if seen_slices.insert(obj) {
                        if let Some(val) = parse_json_relaxed(obj) {
                            values.push(val);
                        }
                    }
                }
            }
        }
    }

    // 2. Scan whole text for balanced top-level JSON objects (last first).
    if seen_slices.insert(raw.trim()) {
        if let Some(val) = parse_json_relaxed(raw.trim()) {
            values.push(val);
        }
    }
    for obj in collect_balanced_objects(raw).into_iter().rev() {
        if seen_slices.insert(obj) {
            if let Some(val) = parse_json_relaxed(obj) {
                values.push(val);
            }
        }
    }

    values
}

fn value_as_clean_string(val: Option<&serde_json::Value>) -> String {
    match val {
        Some(serde_json::Value::String(s)) => s.trim().to_string(),
        Some(serde_json::Value::Array(arr)) => arr
            .iter()
            .filter_map(|v| v.as_str().map(str::trim).filter(|s| !s.is_empty()))
            .collect::<Vec<_>>()
            .join("；"),
        _ => String::new(),
    }
}

fn value_as_usize_id(val: Option<&serde_json::Value>) -> Option<usize> {
    match val? {
        serde_json::Value::Number(n) => n.as_u64().map(|v| v as usize).or_else(|| {
            let f = n.as_f64()?;
            if f.is_finite() && f >= 0.0 && f.fract() == 0.0 {
                Some(f as usize)
            } else {
                None
            }
        }),
        serde_json::Value::String(s) => {
            let t = s.trim().trim_start_matches('#').trim();
            t.parse::<usize>().ok().or_else(|| {
                let digits: String = t.chars().filter(char::is_ascii_digit).collect();
                if digits.is_empty() || digits.len() > 6 {
                    None
                } else {
                    digits.parse::<usize>().ok()
                }
            })
        }
        _ => None,
    }
}

fn extract_partial_json_string_field(raw: &str, field: &str) -> Option<String> {
    let pattern = format!("\"{field}\"");
    let key_pos = raw.find(&pattern)?;
    let rest = &raw[key_pos + pattern.len()..];
    let colon_pos = rest.find(':')?;
    let after_colon = rest[colon_pos + 1..].trim_start();
    if !after_colon.starts_with('"') {
        return None;
    }
    let mut escaped = false;
    for (idx, ch) in after_colon[1..].char_indices() {
        if escaped {
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            let quoted = &after_colon[..=idx + 1];
            return serde_json::from_str::<String>(quoted)
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
        }
    }
    None
}

fn build_workspace_response_from_value(
    val: &serde_json::Value,
    valid_ids: &HashSet<usize>,
) -> Option<WorkspaceAiResponse> {
    let obj = val.as_object()?;
    let summary_raw = value_as_clean_string(
        obj.get("summary")
            .or_else(|| obj.get("overview"))
            .or_else(|| obj.get("conclusion")),
    );
    let priority_raw = value_as_clean_string(
        obj.get("priority_tip")
            .or_else(|| obj.get("next_step"))
            .or_else(|| obj.get("tip"))
            .or_else(|| obj.get("recommendation")),
    );
    let items_arr = obj
        .get("items")
        .or_else(|| obj.get("findings"))
        .or_else(|| obj.get("results"))
        .or_else(|| obj.get("details"))
        .and_then(|v| v.as_array());

    if summary_raw.is_empty() && priority_raw.is_empty() && items_arr.is_none() {
        return None;
    }

    let summary: String = summary_raw.chars().take(800).collect();
    let priority_tip: String = priority_raw.chars().take(360).collect();

    let mut seen = HashSet::new();
    let mut items = Vec::new();
    if let Some(arr) = items_arr {
        for entry in arr {
            let Some(item_obj) = entry.as_object() else {
                continue;
            };
            let Some(id) = value_as_usize_id(item_obj.get("id")) else {
                continue;
            };
            if !valid_ids.contains(&id) || !seen.insert(id) {
                continue;
            }
            let advice: String = value_as_clean_string(
                item_obj
                    .get("advice")
                    .or_else(|| item_obj.get("comment"))
                    .or_else(|| item_obj.get("reason"))
                    .or_else(|| item_obj.get("description"))
                    .or_else(|| item_obj.get("note")),
            )
            .chars()
            .take(400)
            .collect();
            if advice.is_empty() {
                continue;
            }
            let verify_step: String = value_as_clean_string(
                item_obj
                    .get("verify_step")
                    .or_else(|| item_obj.get("verify"))
                    .or_else(|| item_obj.get("check"))
                    .or_else(|| item_obj.get("action")),
            )
            .chars()
            .take(240)
            .collect();
            let risk_str = value_as_clean_string(
                item_obj
                    .get("risk")
                    .or_else(|| item_obj.get("level"))
                    .or_else(|| item_obj.get("severity")),
            );
            items.push(AiItemFinding {
                id,
                risk: parse_risk_level(&risk_str),
                advice,
                verify_step,
            });
        }
    }

    if summary.is_empty() && priority_tip.is_empty() && items.is_empty() {
        return None;
    }

    Some(WorkspaceAiResponse {
        summary,
        priority_tip,
        items,
        applied_thinking_level: None,
        thinking_fallback: false,
    })
}

fn parse_workspace_ai_content(
    raw: &str,
    valid_ids: &HashSet<usize>,
    finish_reason: Option<&str>,
) -> Result<WorkspaceAiResponse, String> {
    let (cleaned, had_unclosed_think) = strip_thinking_blocks(raw);
    if cleaned.is_empty() {
        if had_unclosed_think || finish_reason == Some("length") {
            return Err("模型思考过程过长导致输出截断，请重试或换用快速模型".into());
        }
        return Err("模型未返回有效分析结论".into());
    }

    for val in extract_json_values(&cleaned) {
        if let Some(parsed) = build_workspace_response_from_value(&val, valid_ids) {
            return Ok(parsed);
        }
    }

    // Salvage summary / priority_tip if JSON got truncated mid-array on max_tokens.
    if cleaned.contains('{') {
        let salvaged_summary = extract_partial_json_string_field(&cleaned, "summary")
            .unwrap_or_default()
            .chars()
            .take(600)
            .collect::<String>();
        let salvaged_tip = extract_partial_json_string_field(&cleaned, "priority_tip")
            .unwrap_or_default()
            .chars()
            .take(320)
            .collect::<String>();
        if !salvaged_summary.is_empty() {
            return Ok(WorkspaceAiResponse {
                summary: salvaged_summary,
                priority_tip: salvaged_tip,
                items: Vec::new(),
                applied_thinking_level: None,
                thinking_fallback: false,
            });
        }
    }

    // Graceful plain-text fallback when a model answers directly in prose instead of JSON.
    let stripped_plain = cleaned
        .trim()
        .trim_start_matches("```markdown")
        .trim_start_matches("```md")
        .trim_start_matches("```text")
        .trim_start_matches("```")
        .trim_end_matches("```")
        .trim();
    let looks_like_broken_json = stripped_plain.starts_with('{')
        || stripped_plain.starts_with('[')
        || stripped_plain.starts_with("json\n")
        || stripped_plain.starts_with("json\r\n");
    if !looks_like_broken_json && stripped_plain.chars().count() >= 4 {
        let summary: String = stripped_plain.chars().take(1200).collect();
        return Ok(WorkspaceAiResponse {
            summary,
            priority_tip: String::new(),
            items: Vec::new(),
            applied_thinking_level: None,
            thinking_fallback: false,
        });
    }

    if finish_reason == Some("length") || had_unclosed_think {
        return Err("模型输出被截断，未能生成完整结果，请重试或切换其他模型".into());
    }
    Err("模型回复格式异常，请重试或切换其他模型".into())
}

fn parse_folder_advice_content(
    raw: &str,
    valid_ids: &HashSet<usize>,
    finish_reason: Option<&str>,
) -> Result<Vec<FolderAdvice>, String> {
    let (cleaned, had_unclosed_think) = strip_thinking_blocks(raw);
    if cleaned.is_empty() {
        if had_unclosed_think || finish_reason == Some("length") {
            return Err("模型思考过程过长导致输出截断，请重试或换用快速模型".into());
        }
        return Err("模型未返回可用的目录建议".into());
    }

    for val in extract_json_values(&cleaned) {
        let arr = val
            .as_array()
            .or_else(|| val.get("items").and_then(|v| v.as_array()))
            .or_else(|| val.get("findings").and_then(|v| v.as_array()));
        let Some(arr) = arr else {
            continue;
        };
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for entry in arr {
            let Some(obj) = entry.as_object() else {
                continue;
            };
            let Some(id) = value_as_usize_id(obj.get("id")) else {
                continue;
            };
            if !valid_ids.contains(&id) || !seen.insert(id) {
                continue;
            }
            let advice: String = value_as_clean_string(
                obj.get("advice")
                    .or_else(|| obj.get("reason"))
                    .or_else(|| obj.get("comment")),
            )
            .chars()
            .take(600)
            .collect();
            let verdict_raw = value_as_clean_string(
                obj.get("verdict")
                    .or_else(|| obj.get("decision"))
                    .or_else(|| obj.get("recommendation"))
                    .or_else(|| obj.get("risk")),
            );
            let verdict = normalize_folder_verdict(&verdict_raw).to_string();
            if !advice.is_empty() {
                out.push(FolderAdvice {
                    id,
                    verdict,
                    advice,
                });
            }
        }
        if !out.is_empty() {
            return Ok(out);
        }
    }

    // Salvage complete individual item objects if the outer JSON array was truncated near the tail.
    let mut seen = HashSet::new();
    let mut salvaged = Vec::new();
    for raw_obj in collect_all_balanced_objects(&cleaned) {
        let Some(val) = parse_json_relaxed(raw_obj) else {
            continue;
        };
        let Some(obj) = val.as_object() else {
            continue;
        };
        if obj.contains_key("items") || obj.contains_key("findings") {
            continue;
        }
        let Some(id) = value_as_usize_id(obj.get("id")) else {
            continue;
        };
        if !valid_ids.contains(&id) || !seen.insert(id) {
            continue;
        }
        let advice: String = value_as_clean_string(
            obj.get("advice")
                .or_else(|| obj.get("reason"))
                .or_else(|| obj.get("comment")),
        )
        .chars()
        .take(600)
        .collect();
        let verdict_raw = value_as_clean_string(
            obj.get("verdict")
                .or_else(|| obj.get("decision"))
                .or_else(|| obj.get("recommendation"))
                .or_else(|| obj.get("risk")),
        );
        let verdict = normalize_folder_verdict(&verdict_raw).to_string();
        if !advice.is_empty() {
            salvaged.push(FolderAdvice {
                id,
                verdict,
                advice,
            });
        }
    }
    if !salvaged.is_empty() {
        return Ok(salvaged);
    }

    if finish_reason == Some("length") || had_unclosed_think {
        return Err("模型输出被截断，未能生成完整结果，请重试或换用快速模型".into());
    }
    Err("模型回复格式异常，请重试或更换模型".into())
}

fn normalize_folder_verdict(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "clean" | "safe" | "safe_to_clean" | "recommended" | "low" | "建议清理" | "可清理" => {
            "clean"
        }
        "keep" | "avoid" | "danger" | "high" | "do_not_delete" | "建议保留" | "保留" => {
            "keep"
        }
        _ => "review",
    }
}

fn normalize_impact_verdict(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "safe_clean" | "safe" | "clean" | "low" | "可安全清理" | "建议清理" => {
            "safe_clean"
        }
        "use_special_tool" | "special" | "migrate" | "relocate" | "专项处理" | "建议迁移" => {
            "use_special_tool"
        }
        "prefer_keep" | "keep" | "avoid" | "danger" | "high" | "建议保留" | "保留" => {
            "prefer_keep"
        }
        _ => "clean_with_caution",
    }
}

fn parse_candidate_impact_content(
    raw: &str,
    valid_ids: &HashSet<usize>,
    finish_reason: Option<&str>,
) -> Result<Vec<CandidateImpactAssessment>, String> {
    let (cleaned, had_unclosed_think) = strip_thinking_blocks(raw);
    if cleaned.is_empty() {
        if had_unclosed_think || finish_reason == Some("length") {
            return Err("模型思考过程过长导致输出截断，请重试或换用快速模型".into());
        }
        return Err("模型未返回可用的影响评估结论".into());
    }

    for val in extract_json_values(&cleaned) {
        let arr = val
            .as_array()
            .or_else(|| val.get("items").and_then(|v| v.as_array()))
            .or_else(|| val.get("assessments").and_then(|v| v.as_array()))
            .or_else(|| val.get("findings").and_then(|v| v.as_array()));
        let Some(arr) = arr else {
            continue;
        };
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for entry in arr {
            let Some(obj) = entry.as_object() else {
                continue;
            };
            let Some(id) = value_as_usize_id(obj.get("id")) else {
                continue;
            };
            if !valid_ids.contains(&id) || !seen.insert(id) {
                continue;
            }
            let verdict_raw = value_as_clean_string(
                obj.get("verdict")
                    .or_else(|| obj.get("decision"))
                    .or_else(|| obj.get("risk")),
            );
            let impact: String = value_as_clean_string(
                obj.get("impact")
                    .or_else(|| obj.get("advice"))
                    .or_else(|| obj.get("effect"))
                    .or_else(|| obj.get("reason")),
            )
            .chars()
            .take(500)
            .collect();
            let recovery: String = value_as_clean_string(
                obj.get("recovery")
                    .or_else(|| obj.get("rebuild"))
                    .or_else(|| obj.get("reversibility")),
            )
            .chars()
            .take(240)
            .collect();
            let recommendation: String = value_as_clean_string(
                obj.get("recommendation")
                    .or_else(|| obj.get("action_advice"))
                    .or_else(|| obj.get("verify_step"))
                    .or_else(|| obj.get("suggestion")),
            )
            .chars()
            .take(400)
            .collect();
            if !impact.is_empty() || !recommendation.is_empty() {
                out.push(CandidateImpactAssessment {
                    id,
                    verdict: normalize_impact_verdict(&verdict_raw).to_string(),
                    impact,
                    recovery,
                    recommendation,
                });
            }
        }
        if !out.is_empty() {
            return Ok(out);
        }
    }

    // Salvage complete individual item objects if the outer JSON array was truncated near the tail.
    let mut seen = HashSet::new();
    let mut salvaged = Vec::new();
    for raw_obj in collect_all_balanced_objects(&cleaned) {
        let Some(val) = parse_json_relaxed(raw_obj) else {
            continue;
        };
        let Some(obj) = val.as_object() else {
            continue;
        };
        if obj.contains_key("items") || obj.contains_key("assessments") {
            continue;
        }
        let Some(id) = value_as_usize_id(obj.get("id")) else {
            continue;
        };
        if !valid_ids.contains(&id) || !seen.insert(id) {
            continue;
        }
        let verdict_raw = value_as_clean_string(
            obj.get("verdict")
                .or_else(|| obj.get("decision"))
                .or_else(|| obj.get("risk")),
        );
        let impact: String = value_as_clean_string(
            obj.get("impact")
                .or_else(|| obj.get("advice"))
                .or_else(|| obj.get("effect"))
                .or_else(|| obj.get("reason")),
        )
        .chars()
        .take(500)
        .collect();
        let recovery: String = value_as_clean_string(
            obj.get("recovery")
                .or_else(|| obj.get("rebuild"))
                .or_else(|| obj.get("reversibility")),
        )
        .chars()
        .take(240)
        .collect();
        let recommendation: String = value_as_clean_string(
            obj.get("recommendation")
                .or_else(|| obj.get("action_advice"))
                .or_else(|| obj.get("verify_step"))
                .or_else(|| obj.get("suggestion")),
        )
        .chars()
        .take(400)
        .collect();
        if !impact.is_empty() || !recommendation.is_empty() {
            salvaged.push(CandidateImpactAssessment {
                id,
                verdict: normalize_impact_verdict(&verdict_raw).to_string(),
                impact,
                recovery,
                recommendation,
            });
        }
    }
    if !salvaged.is_empty() {
        return Ok(salvaged);
    }

    if finish_reason == Some("length") || had_unclosed_think {
        return Err("模型输出被截断，未能生成完整评估，请重试或换用快速模型".into());
    }
    Err("模型回复格式异常，请重试或更换模型".into())
}

fn parse_risk_level(raw: &str) -> AiRiskLevel {
    match raw.trim().to_ascii_lowercase().as_str() {
        "low" | "safe" => AiRiskLevel::Low,
        "medium" | "warn" | "warning" | "caution" | "review" => AiRiskLevel::Medium,
        "high" | "danger" | "critical" => AiRiskLevel::High,
        _ => AiRiskLevel::Info,
    }
}

fn scope_guidance(scope: AiWorkspaceScope) -> &'static str {
    match scope {
        AiWorkspaceScope::DiskAnalysis => {
            "Scope: Disk analysis (storage categories, large-file extensions, optional snapshot growth/shrink deltas, NTFS accounting gap, cloud-only placeholders, and cached cleanup totals). \
             Domain rules: \
             - When `measured_ondisk < volume_used`, explain the NTFS gap accurately: hiberfil.sys, pagefile.sys, System Volume Information / restore points, NTFS MFT metadata, and restricted folders (only cite restricted folders if input reports count > 0, and suggest '深度扫描'). \
             - Cloud-only placeholder files occupy near-zero local disk space; never treat them as local bloat or advise deleting them (deleting removes cloud copies; dehydrating frees hydrated local copies). \
             - For `.vhdx` large files, recommend read-only compaction under '清理空间 → 专项清理' rather than deletion. \
             - When snapshot deltas exist, separate observed changes (with exact delta & prior->current values) from plausible causes (marked clearly as likely causes). \
             - Cite exact percentages/sizes and suggest concrete CleanDisk tabs: '清理空间 → 智能清理', '专项清理', '重复文件', or '目录迁移'."
        }
        AiWorkspaceScope::SmartCleanup => {
            "Scope: Smart cleanup candidates split into directly cleanable caches (`cleanable`: L4 low-risk regenerable temp/cache, L3 dev/build/log/installer items with rebuild or redownload cost), special/migration entries (`special_action`: DISM, MSI audit, account audit, local AI models, folder migration), and unruled review clues (`review_clue`). \
             Domain rules: \
             - When evaluating medium/high-risk items (L3/L2/L1), explicitly explain the exact post-cleanup impact: what breaks or slows down (e.g., `rebuild:redownload` means Cargo/npm/pip/Gradle/NuGet will re-download dependencies over the network on next build; `rebuild:instant` on Rust `target/` means next build recompiles; `rebuild:lossy` loses IDE snapshots or standalone installers) vs what remains completely intact (source code, settings, login tokens). \
             - Distinguish directly cleanable items from `special_action` entries (which redirect to '目录迁移' / '专项清理' / OS tools rather than checkbox deletion). \
             - Rank cleanable items strictly by ROI: safety tier (L4 before L3 before unruled clues), reclaimable size, and rebuild cost (low before high). \
             - Explicitly call out any `close:` processes that must exit before cleaning to avoid locked-file skips. \
             - Explain CleanDisk's 4 cleanup tracks accurately: Recycle Bin and same-drive Vault keep files on the source drive until emptied/purged in '恢复中心'; cross-drive Vault frees source drive space immediately while staying restorable (ideal when source free space <12% or <15 GB); permanent delete frees space immediately without recovery. \
             - Give concrete, decisive, evidence-based guidance instead of generic disclaimers."
        }
        AiWorkspaceScope::AppUninstall => {
            "Scope: Installed Windows desktop applications & browser web apps (PWAs) on the '应用卸载' page (anonymized app names, publisher, version, reported/measured size in MiB, install age in days, `stale` broken-entry flag, and `browser_pwa` flag; zero file paths). \
             Domain rules: \
             - Prioritize `stale` entries first (`low` risk): their install directory or uninstaller is already gone; clicking '卸载' in CleanDisk directly cleans their leftover registry key (with automatic 30-day .reg backup). \
             - Highlight largest old/rarely-needed apps (`medium` risk) and note potential duplicates/multiple versions (e.g., side-by-side SDKs, runtimes, or old Python/Node versions) with a concrete check before uninstalling. \
             - Treat system drivers, VC++ Redistributables, .NET runtimes, security tools, and core productivity suites carefully (`high` risk: removing shared runtimes or drivers can break dependent software). \
             - For `browser_pwa` items, note they are lightweight browser web apps (cleaning them removes browser shortcuts/registration, not Chrome/Edge itself). \
             - Never invent usage frequency; only reference size, age, publisher, and tags present in input."
        }
        AiWorkspaceScope::Specialists => {
            "Scope: Specialized cleanup (messaging app storage audit, dynamic virtual disk `.vhdx` compaction, and residual application folders). \
             Domain rules: \
             - Chat databases are strictly L0-protected and must never be recommended for deletion. \
             - For messaging apps located on the system drive, recommend in-app storage relocation settings or same-volume lossless hardlink attachment deduplication ('清理空间 → 重复文件'). \
             - Clearly distinguish high-confidence obsolete folders (missing target / old versions) from 'needs_review' unassociated folders; factor in `inactive_days` and note residual cleanups go into the >=72h rollback Vault."
        }
        AiWorkspaceScope::Duplicates => {
            "Scope: Exact binary duplicate file groups (verified by size + BLAKE3; already-linked hardlinks collapsed; grouped only by extension, single-file size, copy count, and same-volume flag). \
             Domain rules: \
             - Prioritize groups with the highest wasted space and clearest redundancy (installers `.exe`/`.msi`, archives `.zip`/`.7z`, media `.mp4`/`.jpg`). \
             - Explain same-volume NTFS hardlink merge vs Recycle Bin/Vault clearly: hardlink merge keeps every original path openable while storing 1 physical copy (caveat: editing one linked copy changes all linked copies, so avoid hardlinks for independently edited documents). \
             - Cross-volume duplicates cannot be hardlinked; advise keeping the primary/organized copy and removing extra copies via Recycle Bin or Vault."
        }
        AiWorkspaceScope::Migration => {
            "Scope: Cross-drive folder migration using copy -> verify -> NTFS directory junction switch (with source backup retained until user deletes it). \
             Domain rules: \
             - Compare candidate size against available free space on target NTFS drives (recommend keeping >=10-15% headroom on target). \
             - Highlight which folder roles migrate smoothly (media libraries, downloads, general archives, games) vs roles needing caution (active app caches, messaging stores that prefer built-in client relocation, dev toolchains/containers that hold locks). \
             - Remind user to close locking apps before switching, test app read/write after switching, and only delete the source backup after verifying normal operation."
        }
        AiWorkspaceScope::AndroidStorage => {
            "Scope: Mobile device shared storage exposed via USB file transfer. Input contains strictly anonymized device capacity/free/used figures, scanned shared storage totals, unscanned system/app gap (`unscanned_system_apps_mib`), deletable vs read-only totals, optional growth delta since last scan (`since_last_scan_delta_mib` and folder `delta_mib`), folder role breakdowns (`folder_usage`), smart bucket summaries (`bucket_large_video`, `bucket_social_media`, `bucket_screenshots`, `bucket_screen_recordings`, `bucket_recordings`, `bucket_installers`, `bucket_old_large`), confirmed exact duplicate groups (`exact_duplicate`), visually similar photo groups (`similar_photos` with Best-Shot scoring), suspect blurry/dark photo count (`quality_issues`), and largest individual files (`large_file` with `age_days`, `format`, and standard folder `role`). \
             Domain rules: \
             - Accounting gap (`unscanned_system_apps_mib`): when scanned shared storage is much smaller than total phone used space, explain clearly that USB file transfer only exposes shared user storage; the unscanned gap comes from mobile OS partitions, installed app binaries, private app sandboxes (chat databases & caches, game resources), hidden thumbnails/trash bins, and offline caches. Recommend using phone Settings -> Storage or in-app cleaners (such as WeChat Storage Management) for that portion; never advise bypassing mobile OS sandbox protections or fabricate unmeasured app figures. \
             - On-demand scan workflow: CleanDisk keeps initial scan fast (metadata-only) and runs duplicate hashing, similar-photo detection, and offline blur/dark quality screening on demand (with local fingerprint caching). Recommend using '文件' Smart Buckets (e.g. 大视频 / 应用媒体 / 截屏 / 安装包) for instant triage, '重复文件' with '≥ 1 MB' + smart keep policy, '照片筛选' with '并排对比' & '推荐保留' / blurry-dark screening. \
             - History growth (`since_last_scan_delta_mib`): when present, highlight observed growth/shrink deltas with exact figures and clearly separate observed folder growth from plausible causes. \
             - Risk & action calibration: \
               * `low`: confirmed `exact_duplicate` extra copies with `removable > 0` (CleanDisk strictly keeps >=1 verified copy per duplicate group); clearly redundant old app installer packages in Download/Bluetooth ONLY after confirming the app is already installed. \
               * `medium`: large personal videos (`DCIM`/`Movies`), call/voice recordings (`Sounds`), documents/archives (`Documents`/`Download`), screenshots (`Pictures/Screenshots`), social-app saved media, `similar_photos`, and `quality_issues` suspects (always verify via high-res preview or '并排对比'). Strongly recommend '导出' (structured folder-preserving PC offload with BLAKE3 verification, optionally freeing phone space) for large videos / yearly photo archives, or '备份清理' (stored in '恢复中心 → 手机备份') over '直接删除'. \
               * `high`: `read_only` or `custom_folder_readonly` items (protected by CleanDisk; explain they are view-only here and can be inspected via filename -> '定位目录' in Explorer), tight device free space (<15%), or cloud-gallery two-way sync risk (removing local DCIM items may propagate deletions to cloud albums if synced). \
               * `info`: neutral folder/category share baselines. \
             - Never claim an installer, archive, recording, large file, or old file is automatically safe to delete solely from its type, size, or age; always provide a concrete verification step using CleanDisk's high-res preview, '并排对比', smart buckets, or '定位目录'."
        }
        AiWorkspaceScope::Processes => {
            "Scope: Running Windows processes snapshot (names, CPU %, working set memory, disk I/O rate, thread count, user-terminable vs system-protected flag). \
             Domain rules: \
             - Distinguish normal OS/driver/security/system-protected processes (never advise terminating `system_protected`) from user apps. \
             - Remember a single instant CPU spike can be transient (indexing, antivirus scan, compiler, browser tab); advise observing briefly before acting. \
             - Before ending any user process, advise saving work inside the app and closing it normally first."
        }
        AiWorkspaceScope::Startup => {
            "Scope: Windows startup entries (name, user vs machine scope, enabled/disabled/unrecorded state, toggleable vs read-only). \
             Domain rules: \
             - Group clearly into: typically safe to disable (updaters, chat/cloud launchers not needed at login, store helpers), keep enabled (security, audio/GPU/touchpad drivers, hardware hotkey/sync services), and verify first (unfamiliar/vendor tools). \
             - Do not fabricate functionality for obscure/unknown entry names — explicitly label unknown names as needing inspection via file location/publisher."
        }
        AiWorkspaceScope::Device => {
            "Scope: Anonymized Windows hardware specifications (CPU, physical/committed RAM, GPU, displays, physical disks with bus/TRIM/temperature thresholds, firmware security, battery). \
             Domain rules: \
             - Assess practical balance for disk/daily workload: flag RAM load >80% or high commit ratio, SSD missing TRIM, disk temperature approaching or exceeding its warning/critical threshold, legacy HDD on modern OS, or missing Secure Boot/TPM where relevant. \
             - Only flag genuine bottlenecks backed by the metrics; do not invent problems if temperatures, memory, and storage look healthy."
        }
    }
}

#[tauri::command]
pub async fn analyze_workspace_context(
    request: WorkspaceAiRequest,
) -> Result<WorkspaceAiResponse, String> {
    if request.model.trim().is_empty()
        || request.model.len() > 160
        || validate_api_key(request.api_key.trim()).is_err()
    {
        return Err("请先在「设置 → 模型设置」中填写有效的模型与 API Key".into());
    }
    if request.summary_metrics.is_empty() && request.items.is_empty() {
        return Err("当前页面暂无可供分析的数据，请先完成扫描或加载".into());
    }

    let mut endpoint = parse_https_endpoint(&request.endpoint)?;
    let path = endpoint.path().trim_end_matches('/');
    if !path.ends_with("/chat/completions") {
        let base = path
            .strip_suffix("/models")
            .unwrap_or(path)
            .trim_end_matches('/');
        endpoint.set_path(&format!("{base}/chat/completions"));
    }

    let secrets = collect_local_privacy_secrets();
    let summary_metrics: Vec<AiContextMetric> = request
        .summary_metrics
        .into_iter()
        .take(16)
        .filter_map(|m| {
            let key = sanitize_ai_text(&m.key, 44, &secrets);
            let value = sanitize_ai_text(&m.value, 96, &secrets);
            if key.is_empty() || value.is_empty() {
                None
            } else {
                Some(AiContextMetric { key, value })
            }
        })
        .collect();

    let mut seen_req_ids = HashSet::new();
    let items: Vec<AiContextItem> = request
        .items
        .into_iter()
        .take(20)
        .filter_map(|item| {
            if !seen_req_ids.insert(item.id) {
                return None;
            }
            let label = sanitize_ai_text(&item.label, 80, &secrets);
            let category = sanitize_ai_text(&item.category, 48, &secrets);
            if label.is_empty() {
                return None;
            }
            Some(AiContextItem {
                id: item.id,
                label,
                category,
                size_mib: item.size_mib,
                delta_mib: item.delta_mib,
                count: item.count,
                age_days: item.age_days,
                risk_tag: item
                    .risk_tag
                    .map(|s| sanitize_ai_text(&s, 48, &secrets))
                    .filter(|s| !s.is_empty()),
                detail: item
                    .detail
                    .map(|s| sanitize_ai_text(&s, 180, &secrets))
                    .filter(|s| !s.is_empty()),
            })
        })
        .collect();

    if summary_metrics.is_empty() && items.is_empty() {
        return Err("脱敏后无可分析的有效指标".into());
    }

    let question = request
        .user_question
        .as_deref()
        .map(|q| sanitize_ai_text(q, 220, &secrets))
        .filter(|q| !q.is_empty());

    let valid_ids: HashSet<usize> = items.iter().map(|i| i.id).collect();
    let payload = SanitizedWorkspacePayload {
        scope: request.scope,
        summary_metrics,
        items,
        question,
    };

    let lang = if request.language == "zh" {
        "Simplified Chinese"
    } else {
        "English"
    };
    let system_prompt = format!(
        "You are CleanDisk's read-only storage, Windows diagnostics, and USB-connected mobile storage advisor. {} \
         Strict accuracy & brevity rules: \
         1) Input is strictly anonymized. NEVER fabricate paths, filenames, software names, or figures absent from input. \
         2) Ground every point in exact figures (convert MiB >= 1024 to GB via MiB/1024 rounded to 1 decimal). Separate observed facts from hypotheses. \
         3) Answer `question` directly first in `summary`; tailor `priority_tip` and `items` strictly to it. \
         4) NEVER advise shell/PowerShell commands, registry edits, or deletion outside CleanDisk UI. \
         5) Calibrate `risk`: `low` = safe regenerable/stale/lossless; `medium` = verify/backup/close app/rebuild cost; `high` = tight space, shared runtime/driver, data/sync/protected impact, thermal warning; `info` = baseline. \
         6) Select ONLY the top 3-5 highest-impact `items` (exact numeric `id`; skip trivial entries). \
         7) Telegraphic professional {lang} ONLY — lead with verdicts and numbers; ZERO filler, ZERO courtesy prose, ZERO vague disclaimers. Enforce hard brevity: \
            - `summary`: <=65 Chinese chars (<=30 English words), 1-2 crisp lines. \
            - `priority_tip`: <=32 Chinese chars (<=14 English words), 1 direct CleanDisk action + gain. \
            - `advice`: <=36 Chinese chars (<=16 English words) per item. \
            - `verify_step`: <=20 Chinese chars (<=10 English words) per item. \
         8) Output ONLY valid JSON with no markdown fences or extra text: \
         {{\"summary\":\"...\",\"priority_tip\":\"...\",\"items\":[{{\"id\":1,\"risk\":\"low|medium|high|info\",\"advice\":\"...\",\"verify_step\":\"...\"}}]}}.",
        scope_guidance(request.scope)
    );

    let host = endpoint.host_str().unwrap_or_default().to_ascii_lowercase();
    let model_trimmed = request.model.trim().to_string();
    let model_base = model_trimmed
        .to_ascii_lowercase()
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .to_string();
    let is_deep_thinking = request
        .thinking_level
        .as_deref()
        .and_then(normalize_thinking_level_token)
        .is_some_and(|l| matches!(l, "high" | "xhigh" | "max" | "on"));
    let is_openai_reasoning_strict = model_base == "o3"
        || model_base.starts_with("o3-")
        || model_base == "o4-mini"
        || model_base.starts_with("o4-mini-")
        || starts_with_model_token(&model_base, "gpt-5")
        || model_base == "deepseek-reasoner"
        || starts_with_model_token(&model_base, "deepseek-r1");
    let minimax_model = is_minimax_deep_reasoning_model(&model_trimmed);
    let native_minimax = minimax_model
        && matches!(
            host.as_str(),
            "api.minimax.io" | "api.minimax.cn" | "api.minimaxi.com" | "api.minimax.chat"
        );
    let max_tokens = match (minimax_model, is_deep_thinking) {
        (true, _) => 16384,
        (false, true) => 6144,
        (false, false) => 2048,
    };
    let token_param = if native_minimax {
        "max_completion_tokens"
    } else {
        "max_tokens"
    };
    let mut base_body = serde_json::json!({
        "model": model_trimmed,
        "messages": [
            { "role": "system", "content": system_prompt },
            { "role": "user", "content": serde_json::to_string(&payload).map_err(|e| e.to_string())? }
        ]
    });
    if !is_openai_reasoning_strict && !is_deep_thinking && !minimax_model {
        base_body["temperature"] = serde_json::json!(0.2);
    }
    base_body[token_param] = serde_json::json!(max_tokens);
    if native_minimax {
        base_body["reasoning_split"] = serde_json::json!(true);
    }
    let mut primary_body = base_body.clone();
    let applied_thinking = if native_minimax {
        let level = request
            .thinking_level
            .as_deref()
            .and_then(normalize_thinking_level_token)
            .filter(|level| matches!(*level, "low" | "medium" | "high" | "xhigh" | "max"))
            .unwrap_or("low");
        primary_body["reasoning_effort"] = serde_json::json!(level);
        Some(level.to_string())
    } else {
        apply_thinking_param(
            &mut primary_body,
            &host,
            &model_trimmed,
            request.thinking_level.as_deref(),
            request.thinking_param_style,
        )
    };
    let primary_bytes = serde_json::to_vec(&primary_body).map_err(|e| e.to_string())?;
    let fallback_bytes = if applied_thinking.is_some() {
        Some(serde_json::to_vec(&base_body).map_err(|e| e.to_string())?)
    } else {
        None
    };
    let api_key = request.api_key.trim().to_string();
    let cancel_token = register_active_ai_cancel();

    tauri::async_runtime::spawn_blocking(move || {
        let workspace_response_limit = if minimax_model {
            768 * 1024
        } else {
            MAX_CHAT_RESPONSE_BYTES
        };
        let mut resp = send_https_cancellable(
            "POST",
            &endpoint,
            &api_key,
            AuthStyle::Bearer,
            Some(&primary_bytes),
            workspace_response_limit,
            Some(&cancel_token),
        )?;
        let mut effective_thinking = applied_thinking;
        let mut used_fallback = false;
        if !(200..300).contains(&resp.status) {
            let detail = extract_api_error_message(&resp.body);
            if let Some(ref fb_bytes) = fallback_bytes {
                if is_thinking_param_rejection(resp.status, detail.as_deref()) {
                    resp = send_https_cancellable(
                        "POST",
                        &endpoint,
                        &api_key,
                        AuthStyle::Bearer,
                        Some(fb_bytes),
                        workspace_response_limit,
                        Some(&cancel_token),
                    )?;
                    effective_thinking = None;
                    used_fallback = true;
                }
            }
        }
        if !(200..300).contains(&resp.status) {
            return Err(match extract_api_error_message(&resp.body) {
                Some(msg) => format!("模型 API 返回 HTTP {}: {msg}", resp.status),
                None => format!(
                    "模型 API 返回 HTTP {}，请检查地址、密钥、模型及账户额度",
                    resp.status
                ),
            });
        }
        let json: serde_json::Value =
            serde_json::from_slice(&resp.body).map_err(|_| "API 返回了无效的 JSON")?;
        let parse_response = |value: &serde_json::Value| {
            let (content, finish_reason) = extract_choice_text(value)?;
            parse_workspace_ai_content(&content, &valid_ids, finish_reason.as_deref())
        };
        let mut result = parse_response(&json);
        if result.is_err() && workspace_completion_hit_limit(&json) {
            let (retry_body, reduce_effort) = workspace_retry_body(
                if used_fallback {
                    base_body
                } else {
                    primary_body
                },
                token_param,
                minimax_model,
                native_minimax,
            );
            let bytes = serde_json::to_vec(&retry_body).map_err(|e| e.to_string())?;
            let retry = send_https_cancellable(
                "POST",
                &endpoint,
                &api_key,
                AuthStyle::Bearer,
                Some(&bytes),
                workspace_response_limit,
                Some(&cancel_token),
            )?;
            if !(200..300).contains(&retry.status) {
                return Err(format!(
                    "模型重试返回 HTTP {}，请检查模型设置及额度",
                    retry.status
                ));
            }
            let retry_json =
                serde_json::from_slice(&retry.body).map_err(|_| "API 返回了无效的 JSON")?;
            result = parse_response(&retry_json);
            if reduce_effort {
                effective_thinking = Some("low".into());
            }
            used_fallback = true;
        }
        let mut parsed = result?;
        parsed.applied_thinking_level = effective_thinking;
        parsed.thinking_fallback = used_fallback;
        Ok(parsed)
    })
    .await
    .map_err(|e| e.to_string())?
}

struct ActiveAiCancel {
    cancelled: AtomicBool,
    request_handle: Mutex<Option<usize>>,
}

impl ActiveAiCancel {
    fn new() -> Self {
        Self {
            cancelled: AtomicBool::new(false),
            request_handle: Mutex::new(None),
        }
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        #[cfg(windows)]
        {
            if let Some(raw) = self.request_handle.lock().unwrap().take() {
                unsafe {
                    let _ = windows::Win32::Networking::WinHttp::WinHttpCloseHandle(
                        raw as *mut std::ffi::c_void,
                    );
                }
            }
        }
    }
}

fn active_ai_cancel_slot() -> &'static Mutex<Option<Arc<ActiveAiCancel>>> {
    static SLOT: OnceLock<Mutex<Option<Arc<ActiveAiCancel>>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

fn register_active_ai_cancel() -> Arc<ActiveAiCancel> {
    let token = Arc::new(ActiveAiCancel::new());
    let mut slot = active_ai_cancel_slot().lock().unwrap();
    if let Some(prev) = slot.replace(token.clone()) {
        prev.cancel();
    }
    token
}

#[tauri::command]
pub fn cancel_ai_analysis() -> bool {
    let prev = active_ai_cancel_slot().lock().unwrap().take();
    if let Some(token) = prev {
        token.cancel();
        true
    } else {
        false
    }
}

fn is_minimax_deep_reasoning_model(model: &str) -> bool {
    let model = model
        .trim()
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    model == "minimax-m4"
        || model.starts_with("minimax-m4-")
        || model.starts_with("minimax-m3.1-flash")
}

fn workspace_completion_hit_limit(json: &serde_json::Value) -> bool {
    matches!(
        json.pointer("/choices/0/finish_reason")
            .and_then(serde_json::Value::as_str),
        Some("length" | "max_tokens" | "max_output_tokens")
    )
}

fn workspace_retry_body(
    mut body: serde_json::Value,
    token_param: &str,
    minimax_model: bool,
    native_minimax: bool,
) -> (serde_json::Value, bool) {
    body[token_param] = serde_json::json!(if minimax_model { 24576 } else { 12288 });
    let reduce_effort = minimax_model && (native_minimax || body.get("reasoning_effort").is_some());
    if reduce_effort {
        body["reasoning_effort"] = serde_json::json!("low");
    }
    (body, reduce_effort)
}

struct HttpResponse {
    status: u32,
    body: Vec<u8>,
}

#[cfg(windows)]
fn shared_winhttp_session() -> Result<*mut std::ffi::c_void, String> {
    use windows::core::{w, Error, PCWSTR};
    use windows::Win32::Networking::WinHttp::{WinHttpOpen, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY};

    static SESSION: OnceLock<Result<usize, String>> = OnceLock::new();
    let res = SESSION.get_or_init(|| {
        let h = unsafe {
            WinHttpOpen(
                w!("CleanDisk"),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            )
        };
        if h.is_null() {
            Err(format!("无法连接模型 API: {}", Error::from_win32()))
        } else {
            Ok(h as usize)
        }
    });
    match res {
        Ok(raw) => Ok(*raw as *mut std::ffi::c_void),
        Err(msg) => Err(msg.clone()),
    }
}

#[cfg(windows)]
fn send_https(
    method: &str,
    endpoint: &Url,
    key: &str,
    auth: AuthStyle,
    body: Option<&[u8]>,
    max_response_bytes: usize,
) -> Result<HttpResponse, String> {
    send_https_cancellable(method, endpoint, key, auth, body, max_response_bytes, None)
}

#[cfg(windows)]
fn send_https_cancellable(
    method: &str,
    endpoint: &Url,
    key: &str,
    auth: AuthStyle,
    body: Option<&[u8]>,
    max_response_bytes: usize,
    cancel: Option<&Arc<ActiveAiCancel>>,
) -> Result<HttpResponse, String> {
    use std::ffi::c_void;
    use std::ptr::null;
    use windows::core::{Error, PCWSTR};
    use windows::Win32::Networking::WinHttp::*;

    struct Handle(*mut c_void);
    impl Drop for Handle {
        fn drop(&mut self) {
            let _ = unsafe { WinHttpCloseHandle(self.0) };
        }
    }
    struct CancellableRequestHandle<'a> {
        raw: *mut c_void,
        cancel: Option<&'a Arc<ActiveAiCancel>>,
    }
    impl Drop for CancellableRequestHandle<'_> {
        fn drop(&mut self) {
            if let Some(tok) = self.cancel {
                if let Some(raw) = tok.request_handle.lock().unwrap().take() {
                    let _ = unsafe { WinHttpCloseHandle(raw as *mut c_void) };
                }
            } else {
                let _ = unsafe { WinHttpCloseHandle(self.raw) };
            }
        }
    }
    fn opened(handle: *mut c_void) -> Result<Handle, String> {
        if handle.is_null() {
            Err(format!("无法连接模型 API: {}", Error::from_win32()))
        } else {
            Ok(Handle(handle))
        }
    }
    let map_err = |e: Error| -> String {
        if cancel.is_some_and(|c| c.is_cancelled()) {
            "已停止本次分析".into()
        } else {
            format!("模型 API 请求失败: {e}")
        }
    };

    if cancel.is_some_and(|c| c.is_cancelled()) {
        return Err("已停止本次分析".into());
    }

    let method_w: Vec<u16> = method.encode_utf16().chain([0]).collect();
    let host: Vec<u16> = endpoint
        .host_str()
        .unwrap_or_default()
        .trim_matches(['[', ']'])
        .encode_utf16()
        .chain([0])
        .collect();
    let path: Vec<u16> = endpoint.path().encode_utf16().chain([0]).collect();
    let auth_header = match auth {
        AuthStyle::Bearer => format!("Authorization: Bearer {key}\r\n"),
        AuthStyle::GoogleApiKey => format!("x-goog-api-key: {key}\r\n"),
    };
    let header_str = if body.is_some() {
        format!("Accept: application/json\r\nContent-Type: application/json\r\n{auth_header}")
    } else {
        format!("Accept: application/json\r\n{auth_header}")
    };
    let headers: Vec<u16> = header_str.encode_utf16().collect();
    let payload = body.unwrap_or(&[]);

    unsafe {
        let session = shared_winhttp_session()?;
        let connection = opened(WinHttpConnect(
            session,
            PCWSTR(host.as_ptr()),
            endpoint.port().unwrap_or(443),
            0,
        ))?;
        let req_raw = WinHttpOpenRequest(
            connection.0,
            PCWSTR(method_w.as_ptr()),
            PCWSTR(path.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            null(),
            WINHTTP_FLAG_SECURE,
        );
        if req_raw.is_null() {
            return Err(format!("无法连接模型 API: {}", Error::from_win32()));
        }
        if let Some(tok) = cancel {
            let mut guard = tok.request_handle.lock().unwrap();
            if tok.is_cancelled() {
                drop(guard);
                let _ = WinHttpCloseHandle(req_raw);
                return Err("已停止本次分析".into());
            }
            *guard = Some(req_raw as usize);
        }
        let request = CancellableRequestHandle {
            raw: req_raw,
            cancel,
        };
        let recv_timeout = if body.is_some() { 90000 } else { 15000 };
        WinHttpSetTimeouts(request.raw, 5000, 8000, 12000, recv_timeout).map_err(map_err)?;
        WinHttpSetOption(
            Some(request.raw),
            WINHTTP_OPTION_DISABLE_FEATURE,
            Some(&WINHTTP_DISABLE_REDIRECTS.to_ne_bytes()),
        )
        .map_err(map_err)?;
        let opt_ptr = if payload.is_empty() {
            None
        } else {
            Some(payload.as_ptr().cast())
        };
        WinHttpSendRequest(
            request.raw,
            Some(&headers),
            opt_ptr,
            payload.len() as u32,
            payload.len() as u32,
            0,
        )
        .map_err(map_err)?;
        WinHttpReceiveResponse(request.raw, std::ptr::null_mut()).map_err(map_err)?;
        let mut status = 0u32;
        let mut size = 4;
        let mut index = 0;
        WinHttpQueryHeaders(
            request.raw,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&mut status as *mut u32).cast()),
            &mut size,
            &mut index,
        )
        .map_err(map_err)?;

        let cap = if (200..300).contains(&status) {
            max_response_bytes
        } else {
            64 * 1024
        };
        let mut output = Vec::new();
        let mut buffer = [0u8; 8192];
        loop {
            if cancel.is_some_and(|c| c.is_cancelled()) {
                return Err("已停止本次分析".into());
            }
            let mut read = 0;
            WinHttpReadData(
                request.raw,
                buffer.as_mut_ptr().cast(),
                buffer.len() as u32,
                &mut read,
            )
            .map_err(map_err)?;
            if read == 0 {
                return Ok(HttpResponse {
                    status,
                    body: output,
                });
            }
            let take = (read as usize).min(cap.saturating_sub(output.len()));
            output.extend_from_slice(&buffer[..take]);
            if output.len() >= cap {
                if (200..300).contains(&status) {
                    return Err("模型 API 响应超出大小限制".into());
                }
                return Ok(HttpResponse {
                    status,
                    body: output,
                });
            }
        }
    }
}

#[cfg(not(windows))]
fn send_https(
    _: &str,
    _: &Url,
    _: &str,
    _: AuthStyle,
    _: Option<&[u8]>,
    _: usize,
) -> Result<HttpResponse, String> {
    Err("AI cleanup is available on Windows.".into())
}

#[cfg(not(windows))]
fn send_https_cancellable(
    _: &str,
    _: &Url,
    _: &str,
    _: AuthStyle,
    _: Option<&[u8]>,
    _: usize,
    _: Option<&Arc<ActiveAiCancel>>,
) -> Result<HttpResponse, String> {
    Err("AI cleanup is available on Windows.".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_versioned_probe_candidates() {
        let deepseek = Url::parse("https://api.deepseek.com").unwrap();
        let cands = build_model_probe_candidates(&deepseek);
        assert_eq!(cands[0].api_version, "v1");
        assert_eq!(
            cands[0].models_url.as_str(),
            "https://api.deepseek.com/v1/models"
        );
        assert_eq!(
            cands[1].models_url.as_str(),
            "https://api.deepseek.com/models"
        );

        let full_chat = Url::parse("https://api.openai.com/v1/chat/completions").unwrap();
        let cands = build_model_probe_candidates(&full_chat);
        assert_eq!(cands.len(), 1);
        assert_eq!(cands[0].api_version, "v1");
        assert_eq!(cands[0].resolved_base_url, "https://api.openai.com/v1");
        assert_eq!(
            cands[0].models_url.as_str(),
            "https://api.openai.com/v1/models"
        );

        let gemini = Url::parse("https://generativelanguage.googleapis.com").unwrap();
        let cands = build_model_probe_candidates(&gemini);
        assert_eq!(cands[0].api_version, "v1beta/openai");
        assert_eq!(cands[1].auth, AuthStyle::GoogleApiKey);
    }

    #[test]
    fn filters_deprecated_non_chat_and_sorts_newest_first() {
        let payload = serde_json::json!({
            "data": [
                { "id": "gpt-3.5-turbo", "created": 1677610602 },
                { "id": "text-embedding-3-large", "created": 1750000000 },
                { "id": "whisper-1", "created": 1750000000 },
                { "id": "gpt-4.5-preview-2025-02-27", "created": 1740614400 },
                { "id": "gpt-4.1", "created": 1744588800 },
                { "id": "gpt-4.1-2025-04-14", "created": 1744588900 },
                { "id": "gpt-5", "created": 1754524800 },
                { "id": "gpt-5.2", "created": 1765000000 },
                { "id": "retired-custom", "created": 1770000000, "deprecated": true },
                { "id": "sunset-custom", "created": 1770000000, "sunset": "2024-01-01" },
                { "id": "o4-mini-2025-04-16", "created": 1744761600 }
            ]
        });
        let now = Utc
            .with_ymd_and_hms(2026, 12, 7, 0, 0, 0)
            .unwrap()
            .timestamp();
        let raw = parse_models_payload(&payload, now).unwrap();
        let (models, total, filtered) = curate_recent_models(raw, 3, now);
        assert_eq!(total, 11);
        assert_eq!(models.len(), 3);
        assert_eq!(filtered, 8);
        assert_eq!(models[0].id, "gpt-5.2");
        assert_eq!(models[1].id, "gpt-5");
        assert_eq!(models[2].id, "o4-mini-2025-04-16");
    }

    #[test]
    fn filters_minimax_below_m3_and_non_chat_media() {
        let ts = |y, m, d| Utc.with_ymd_and_hms(y, m, d, 0, 0, 0).unwrap().timestamp();
        let payload = serde_json::json!({
            "data": [
                { "id": "MiniMax-M4", "created": ts(2026, 12, 3) },
                { "id": "MiniMax-M3.1-Flash", "created": ts(2026, 9, 16) },
                { "id": "MiniMax-M3", "created": ts(2026, 6, 1) },
                { "id": "MiniMax-M2.7-highspeed", "created": ts(2026, 3, 18) },
                { "id": "MiniMax-M2.7", "created": ts(2026, 3, 18) },
                { "id": "MiniMax-M2.5-highspeed", "created": ts(2026, 1, 20) },
                { "id": "MiniMax-M2.5", "created": ts(2026, 1, 20) },
                { "id": "MiniMax-M2", "created": ts(2025, 10, 15) },
                { "id": "MiniMax-M1", "created": ts(2025, 6, 16) },
                { "id": "MiniMax-Text-01", "created": ts(2025, 1, 15) },
                { "id": "abab6.5s-chat", "created": ts(2024, 5, 1) },
                { "id": "speech-02-hd", "created": ts(2026, 8, 1) },
                { "id": "embo-01", "created": ts(2025, 4, 1) },
                { "id": "music-2.0", "created": ts(2026, 10, 1) }
            ]
        });
        let now = ts(2026, 12, 8);
        let raw = parse_models_payload(&payload, now).unwrap();
        let (models, total, filtered) = curate_recent_models(raw, DEFAULT_MAX_MODELS, now);
        let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(total, 14);
        assert_eq!(ids, vec!["MiniMax-M4", "MiniMax-M3.1-Flash", "MiniMax-M3"]);
        assert_eq!(filtered, 11);
    }

    #[test]
    fn prunes_older_generations_and_stale_models_generically() {
        let ts = |y, m, d| Utc.with_ymd_and_hms(y, m, d, 0, 0, 0).unwrap().timestamp();
        let payload = serde_json::json!({
            "data": [
                { "id": "Acme-X6", "created": ts(2026, 12, 1) },
                { "id": "Acme-X5.2-Flash", "created": ts(2026, 9, 10) },
                { "id": "Acme-X5", "created": ts(2026, 6, 20) },
                { "id": "Acme-X4.5", "created": ts(2026, 5, 1) },
                { "id": "Acme-LegacyPro", "created": ts(2026, 2, 1) }
            ]
        });
        let now = ts(2026, 12, 8);
        let raw = parse_models_payload(&payload, now).unwrap();
        let (models, _, _) = curate_recent_models(raw, DEFAULT_MAX_MODELS, now);
        let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, vec!["Acme-X6", "Acme-X5.2-Flash", "Acme-X5"]);
    }

    #[test]
    fn preserves_token_boundaries_and_rolling_aliases() {
        assert!(is_non_chat_or_retired_id("MiniMax-M2.7-highspeed"));
        assert!(!is_non_chat_or_retired_id("MiniMax-M20"));
        assert!(!is_non_chat_or_retired_id("deepseek-chat"));
        assert_eq!(extract_series_and_major("deepseek-chat"), None);
        assert_eq!(
            extract_series_and_major("MiniMax-M3.1-Flash"),
            Some(("minimax-m".into(), 3))
        );
        assert_eq!(
            extract_series_and_major("claude-sonnet-5-5"),
            Some(("claude".into(), 5))
        );
    }

    #[test]
    fn deduplicates_dated_snapshots_and_sorts_by_version_without_timestamps() {
        let payload = serde_json::json!({
            "models": [
                { "name": "models/gemini-1.5-pro", "supportedGenerationMethods": ["generateContent"] },
                { "name": "models/gemini-2.5-flash", "supportedGenerationMethods": ["generateContent"] },
                { "name": "models/gemini-2.5-flash-2025-05-20", "supportedGenerationMethods": ["generateContent"] },
                { "name": "models/gemini-3.0-pro", "supportedGenerationMethods": ["generateContent"] },
                { "name": "models/embedding-001", "supportedGenerationMethods": ["embedContent"] }
            ]
        });
        let now = Utc
            .with_ymd_and_hms(2026, 12, 7, 0, 0, 0)
            .unwrap()
            .timestamp();
        let raw = parse_models_payload(&payload, now).unwrap();
        let (models, _, _) = curate_recent_models(raw, 6, now);
        let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, vec!["gemini-3.0-pro", "gemini-2.5-flash"]);
    }

    #[test]
    fn sanitize_ai_text_strips_paths_network_ids_and_usernames() {
        let secrets = vec![
            "alice".to_string(),
            "WORKSTATION-99".to_string(),
            "张敏".to_string(),
        ];
        assert_eq!(
            sanitize_ai_text(r"Check C:\Users\alice\secret.pst now", 120, &secrets),
            "Check [redacted] now"
        );
        assert_eq!(
            sanitize_ai_text(
                r"UNC \\fileserver\share\doc and file:///d:/a",
                120,
                &secrets
            ),
            "UNC [redacted] and [redacted]"
        );
        assert_eq!(
            sanitize_ai_text(
                "IP 192.168.1.42 MAC AA:BB:CC:DD:EE:FF mail a@b.com",
                120,
                &secrets
            ),
            "IP [redacted] MAC [redacted] mail [redacted]"
        );
        assert_eq!(
            sanitize_ai_text("User alice on WORKSTATION-99 张敏的缓存", 120, &secrets),
            "User [redacted] on [redacted] [redacted]的缓存"
        );
        // Preserves safe technical metadata (including anonymized Android folder roles)
        assert_eq!(
            sanitize_ai_text(
                "Antigravity.exe · DDR5 4800 MT/s · .vhdx · 32.0 GB · 32.0.15.6094",
                120,
                &secrets
            ),
            "Antigravity.exe · DDR5 4800 MT/s · .vhdx · 32.0 GB · 32.0.15.6094"
        );
        assert_eq!(
            sanitize_ai_text(
                "reclaimable=128MiB · removable=2/3 · format=.mp4 · role=DCIM/Camera",
                180,
                &secrets
            ),
            "reclaimable=128MiB · removable=2/3 · format=.mp4 · role=DCIM/Camera"
        );
        assert!(
            scope_guidance(AiWorkspaceScope::AndroidStorage).contains("unscanned_system_apps_mib")
        );
    }

    #[test]
    fn minimax_truncation_retry_uses_a_larger_budget_without_rendering_reasoning() {
        let response = serde_json::json!({"choices": [{
            "finish_reason": "length",
            "message": { "content": "", "reasoning_content": "internal reasoning" }
        }]});
        assert!(workspace_completion_hit_limit(&response));
        assert!(extract_choice_text(&response).is_err());
        assert!(is_minimax_deep_reasoning_model("MiniMax/MiniMax-M4"));
        assert!(!is_minimax_deep_reasoning_model("MiniMax-M3"));
        let body = serde_json::json!({"max_completion_tokens": 16384, "reasoning_effort": "high"});
        let (retry, reduced) = workspace_retry_body(body, "max_completion_tokens", true, true);
        assert_eq!(retry["max_completion_tokens"], 24576);
        assert_eq!(retry["reasoning_effort"], "low");
        assert!(reduced);
        let (proxy, reduced) =
            workspace_retry_body(serde_json::json!({}), "max_tokens", true, false);
        assert_eq!(proxy["max_tokens"], 24576);
        assert!(proxy.get("reasoning_effort").is_none() && !reduced);
        assert!(!workspace_completion_hit_limit(
            &serde_json::json!({"error": {"message": "unauthorized"}})
        ));
    }

    #[test]
    fn parse_workspace_ai_handles_think_tags_nulls_string_ids_and_trailing_commas() {
        let valid: HashSet<usize> = [1, 2].into_iter().collect();
        let raw = "<think>\nNeed to output schema like {id} and {summary}.\n</think>\n\
                   Here is the analysis:\n```json\n\
                   {\"summary\":\"ok {nested}\",\"priority_tip\":null,\"items\":[\
                   {\"id\":\"#1\",\"risk\":\"low\",\"advice\":\"Safe cache\",\"verify_step\":null,},\
                   {\"id\":2,\"risk\":\"review\",\"advice\":\"Check folder\",\"verify_step\":\"Open it\"}\
                   ],}\n```\nDone.";
        let parsed = parse_workspace_ai_content(raw, &valid, Some("stop")).unwrap();
        assert_eq!(parsed.summary, "ok {nested}");
        assert_eq!(parsed.priority_tip, "");
        assert_eq!(parsed.items.len(), 2);
        assert_eq!(parsed.items[0].id, 1);
        assert_eq!(parsed.items[0].risk, AiRiskLevel::Low);
        assert_eq!(parsed.items[1].id, 2);
        assert_eq!(parsed.items[1].risk, AiRiskLevel::Medium);
    }

    #[test]
    fn parse_workspace_ai_handles_unclosed_think_truncation_and_prose_fallback() {
        let valid: HashSet<usize> = [1].into_iter().collect();
        let truncated = "<think>Still thinking about C drive categories...";
        let err = parse_workspace_ai_content(truncated, &valid, Some("length")).unwrap_err();
        assert!(err.contains("截断"));

        let prose =
            "<think>Quick check.</think>\n主要空间由应用程序与系统文件占用，建议优先查看大文件。";
        let ok = parse_workspace_ai_content(prose, &valid, Some("stop")).unwrap();
        assert!(ok.summary.contains("主要空间"));
        assert!(ok.items.is_empty());

        let partial = "{\"summary\":\"系统与应用程序占比较高\",\"priority_tip\":\"先扫描临时缓存\",\"items\":[{\"id\":1,\"advice\":\"unterminated";
        let salvaged = parse_workspace_ai_content(partial, &valid, Some("length")).unwrap();
        assert_eq!(salvaged.summary, "系统与应用程序占比较高");
        assert_eq!(salvaged.priority_tip, "先扫描临时缓存");
    }

    #[test]
    fn extract_choice_text_handles_part_arrays_and_minimax_base_resp() {
        let parts_json = serde_json::json!({
            "choices": [{
                "finish_reason": "stop",
                "message": {
                    "content": [
                        { "type": "thinking", "text": "internal {draft}" },
                        { "type": "text", "text": "{\"summary\":\"done\",\"items\":[]}" }
                    ]
                }
            }]
        });
        let (text, reason) = extract_choice_text(&parts_json).unwrap();
        assert_eq!(reason.as_deref(), Some("stop"));
        assert_eq!(text, "{\"summary\":\"done\",\"items\":[]}");

        let err_json = serde_json::json!({
            "base_resp": { "status_code": 1004, "status_msg": "invalid api key" }
        });
        let err = extract_choice_text(&err_json).unwrap_err();
        assert!(err.contains("invalid api key"));
    }

    #[test]
    fn thinking_capability_never_guesses_unknown_models_and_reads_metadata() {
        // Unknown model like MiniMax-M4 returns Unknown (never fabricated levels)
        let unknown = infer_official_thinking_spec("api.minimaxi.com", "MiniMax-M4");
        assert!(!unknown.configurable);
        assert!(unknown.levels.is_empty());
        assert_eq!(unknown.source, ThinkingSupportSource::Unknown);

        // Verified official specs
        let ds_chat = infer_official_thinking_spec("api.deepseek.com", "deepseek-chat");
        assert!(ds_chat.configurable);
        assert_eq!(ds_chat.param_style, ThinkingParamStyle::ThinkingToggle);
        assert_eq!(ds_chat.levels, vec!["off", "on"]);

        let ds_r = infer_official_thinking_spec("api.deepseek.com", "deepseek-reasoner");
        assert!(!ds_r.configurable);
        assert_eq!(ds_r.source, ThinkingSupportSource::OfficialSpec);

        let gem_flash =
            infer_official_thinking_spec("generativelanguage.googleapis.com", "gemini-2.5-flash");
        assert!(gem_flash.configurable);
        assert_eq!(gem_flash.levels, vec!["none", "low", "medium", "high"]);

        // Explicit API metadata array overrides spec with exact levels
        let meta_obj = serde_json::json!({
            "id": "custom-reasoner",
            "capabilities": {
                "reasoning_effort_levels": ["high", "minimal", "low", "xhigh", "medium"]
            }
        });
        let meta = extract_thinking_from_model_json(meta_obj.as_object().unwrap()).unwrap();
        assert!(meta.configurable);
        assert_eq!(meta.source, ThinkingSupportSource::ApiMetadata);
        assert_eq!(
            meta.levels,
            vec!["minimal", "low", "medium", "high", "xhigh"]
        );

        // Bare `thinking: true` does NOT fabricate levels
        let bare_true = serde_json::json!({ "id": "mystery", "thinking": true });
        assert!(extract_thinking_from_model_json(bare_true.as_object().unwrap()).is_none());

        // OpenRouter supported_parameters without reasoning marks non-configurable
        let or_plain = serde_json::json!({
            "id": "plain/chat",
            "supported_parameters": ["temperature", "max_tokens"]
        });
        let plain_cap = extract_thinking_from_model_json(or_plain.as_object().unwrap()).unwrap();
        assert!(!plain_cap.configurable);
        assert_eq!(plain_cap.source, ThinkingSupportSource::ApiMetadata);
    }

    #[test]
    fn extracts_effort_levels_from_strict_api_validation_errors() {
        let msg = "Invalid value: '__cleandisk_probe__'. Supported values are: 'low', 'medium', and 'high'.";
        assert_eq!(
            extract_allowed_effort_levels_from_error(msg),
            Some(vec!["low".into(), "medium".into(), "high".into()])
        );
        let msg2 = "reasoning_effort must be one of [none, minimal, low, medium, high, xhigh]";
        assert_eq!(
            extract_allowed_effort_levels_from_error(msg2),
            Some(vec![
                "none".into(),
                "minimal".into(),
                "low".into(),
                "medium".into(),
                "high".into(),
                "xhigh".into()
            ])
        );
        // Unrelated unknown-parameter error returns None
        assert_eq!(
            extract_allowed_effort_levels_from_error("Unknown parameter: 'reasoning_effort'"),
            None
        );
        assert!(error_indicates_thinking_toggle(
            "Invalid thinking.type: expected 'enabled' or 'disabled'"
        ));
    }

    #[cfg(windows)]
    #[test]
    fn dpapi_ai_key_roundtrip_encrypts_and_clears_file() {
        let dir = std::env::temp_dir().join(format!("cleandisk-key-{}", uuid::Uuid::new_v4()));
        let key_path = dir.join("ai-key.dpapi");
        let sample = "sk-test-cleandisk-dpapi-9876543210";

        assert_eq!(load_ai_api_key_at(&key_path).unwrap(), "");
        save_ai_api_key_at(&key_path, sample).unwrap();
        let raw = std::fs::read(&key_path).unwrap();
        assert!(!raw.is_empty());
        assert!(
            !raw.windows(sample.len()).any(|w| w == sample.as_bytes()),
            "ciphertext must not contain plaintext API key"
        );
        assert_eq!(load_ai_api_key_at(&key_path).unwrap(), sample);

        save_ai_api_key_at(&key_path, "   ").unwrap();
        assert!(!key_path.exists());
        assert_eq!(load_ai_api_key_at(&key_path).unwrap(), "");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sanitize_folder_path_strips_username_and_personal_segments() {
        let (p1, k1) = sanitize_folder_path_for_ai(r"C:\Users\demo\.cc-switch\logs");
        assert_eq!(p1, r"%USERPROFILE%\.cc-switch\logs");
        assert_eq!(k1, "user_dot_dir");
        assert!(!p1.contains("demo"));

        let (p2, k2) = sanitize_folder_path_for_ai(r"C:\Users\alice\AppData\Local\SomeApp\Cache");
        assert_eq!(p2, r"%LOCALAPPDATA%\SomeApp\Cache");
        assert_eq!(k2, "appdata_local");
        assert!(!p2.contains("alice"));

        let (p3, k3) = sanitize_folder_path_for_ai(r"D:\SecretClient\ProjectX\SomeTool\cache");
        assert_eq!(p3, r"<DRIVE>\...\SomeTool\cache");
        assert_eq!(k3, "other_drive");
        assert!(!p3.contains("SecretClient"));
        assert!(!p3.contains("ProjectX"));
    }

    #[test]
    fn inspect_folder_ai_metadata_collects_extensions_and_safety_flags() {
        let dir = std::env::temp_dir().join(format!("cleandisk-ai-meta-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("app.log"), vec![b'x'; 256 * 1024]).unwrap();
        std::fs::write(dir.join("index.json"), b"{}").unwrap();

        let meta = inspect_folder_ai_metadata_local(&dir);
        assert_eq!(meta.sampled_files, 2);
        assert!(meta.top_extensions.iter().any(|s| s.starts_with(".log")));
        assert!(!meta.has_db_files);
        assert!(
            !meta.has_config_or_cred,
            "cache index.json should not trigger cred flag"
        );
        assert!(!meta.has_executables);
        assert!(!meta.has_user_docs);
        assert_eq!(meta.newest_age_days, Some(0));

        std::fs::write(dir.join("state.sqlite"), b"SQLite format 3").unwrap();
        std::fs::write(dir.join("settings.toml"), b"k=1").unwrap();
        let meta2 = inspect_folder_ai_metadata_local(&dir);
        assert!(meta2.has_db_files);
        assert!(meta2.has_config_or_cred);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_folder_advice_parses_verdict_and_defaults_safely() {
        let valid: HashSet<usize> = [0, 1, 2].into_iter().collect();
        let raw = r#"{"items":[
            {"id":0,"verdict":"clean","advice":"纯 .log 运行日志，可安全清理。"},
            {"id":1,"verdict":"keep","advice":"包含 sqlite 数据库，建议保留。"},
            {"id":2,"advice":"无 verdict 时回退为谨慎复核。"}
        ]}"#;
        let parsed = parse_folder_advice_content(raw, &valid, Some("stop")).unwrap();
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0].verdict, "clean");
        assert_eq!(parsed[1].verdict, "keep");
        assert_eq!(parsed[2].verdict, "review");
    }

    #[test]
    fn inspect_folder_ai_metadata_handles_standalone_files_and_candidate_impact_parses() {
        let dir = std::env::temp_dir().join(format!("cleandisk-ai-file-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let installer = dir.join("setup-x64.exe");
        std::fs::write(&installer, vec![0u8; 512 * 1024]).unwrap();

        let meta = inspect_folder_ai_metadata_local(&installer);
        assert_eq!(meta.sampled_files, 1);
        assert!(meta.has_executables);
        assert!(meta.top_extensions.iter().any(|s| s.starts_with(".exe")));

        let valid: HashSet<usize> = [0, 1, 2].into_iter().collect();
        let raw = r#"{"items":[
            {"id":0,"verdict":"safe_clean","impact":"仅删除编译产物，源码不受影响。","recovery":"重新编译即可重建","recommendation":"可放心勾选清理"},
            {"id":1,"verdict":"use_special_tool","impact":"WinSxS 含硬链接，不可直接删。","recovery":"需使用 DISM","recommendation":"点开 DISM 工具执行"},
            {"id":2,"verdict":"prefer_keep","impact":"包含业务数据库文件。","recovery":"不可重建","recommendation":"建议保留"}
        ]}"#;
        let parsed = parse_candidate_impact_content(raw, &valid, Some("stop")).unwrap();
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0].verdict, "safe_clean");
        assert_eq!(parsed[1].verdict, "use_special_tool");
        assert_eq!(parsed[2].verdict, "prefer_keep");

        // Truncated tail array should salvage complete item objects instead of failing.
        let truncated = r#"{"items":[{"id":0,"verdict":"safe_clean","impact":"仅删除临时缓存","recovery":"自动重建","recommendation":"可清理"},{"id":1,"verdict":"prefer_keep","impact":"截断了"#;
        let salvaged = parse_candidate_impact_content(truncated, &valid, Some("length")).unwrap();
        assert_eq!(salvaged.len(), 1);
        assert_eq!(salvaged[0].id, 0);
        assert_eq!(salvaged[0].verdict, "safe_clean");
        assert!(is_reasoning_or_thinking_model("MiniMax-M2.7"));
        assert!(is_reasoning_or_thinking_model("deepseek-reasoner"));
        assert!(!is_reasoning_or_thinking_model("gpt-4o-mini"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}

fn ai_key_store_path() -> PathBuf {
    cleandisk_core::default_db_path()
        .parent()
        .map(|p| p.join("ai-key.dpapi"))
        .unwrap_or_else(|| PathBuf::from("ai-key.dpapi"))
}

#[cfg(windows)]
fn dpapi_encrypt_user(plaintext: &[u8]) -> Result<Vec<u8>, String> {
    use windows::Win32::Foundation::{LocalFree, HLOCAL};
    use windows::Win32::Security::Cryptography::{
        CryptProtectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    let mut input = plaintext.to_vec();
    let mut entropy = AI_KEY_DPAPI_ENTROPY.to_vec();
    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: input.len() as u32,
        pbData: input.as_mut_ptr(),
    };
    let entropy_blob = CRYPT_INTEGER_BLOB {
        cbData: entropy.len() as u32,
        pbData: entropy.as_mut_ptr(),
    };
    let mut out_blob = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptProtectData(
            &in_blob,
            None,
            Some(&entropy_blob),
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
        .map_err(|e| format!("无法加密保存 API Key: {e}"))?;
        let slice = std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize);
        let result = slice.to_vec();
        let _ = LocalFree(HLOCAL(out_blob.pbData.cast()));
        Ok(result)
    }
}

#[cfg(windows)]
fn dpapi_decrypt_user(ciphertext: &[u8]) -> Result<Vec<u8>, String> {
    use windows::Win32::Foundation::{LocalFree, HLOCAL};
    use windows::Win32::Security::Cryptography::{
        CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    let mut input = ciphertext.to_vec();
    let mut entropy = AI_KEY_DPAPI_ENTROPY.to_vec();
    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: input.len() as u32,
        pbData: input.as_mut_ptr(),
    };
    let entropy_blob = CRYPT_INTEGER_BLOB {
        cbData: entropy.len() as u32,
        pbData: entropy.as_mut_ptr(),
    };
    let mut out_blob = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptUnprotectData(
            &in_blob,
            None,
            Some(&entropy_blob),
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
        .map_err(|e| format!("无法解密已保存的 API Key: {e}"))?;
        let slice = std::slice::from_raw_parts_mut(out_blob.pbData, out_blob.cbData as usize);
        let result = slice.to_vec();
        for b in slice.iter_mut() {
            *b = 0;
        }
        let _ = LocalFree(HLOCAL(out_blob.pbData.cast()));
        Ok(result)
    }
}

#[cfg(not(windows))]
fn dpapi_encrypt_user(_plaintext: &[u8]) -> Result<Vec<u8>, String> {
    Err("Encrypted API key storage is supported on Windows.".into())
}

#[cfg(not(windows))]
fn dpapi_decrypt_user(_ciphertext: &[u8]) -> Result<Vec<u8>, String> {
    Err("Encrypted API key storage is supported on Windows.".into())
}

fn save_ai_api_key_at(path: &Path, api_key: &str) -> Result<(), String> {
    let trimmed = api_key.trim();
    if trimmed.is_empty() {
        match std::fs::remove_file(path) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(format!("无法清除已保存的 API Key: {e}")),
        }
    }
    if trimmed.len() > MAX_AI_KEY_BYTES || trimmed.chars().any(|c| c.is_control()) {
        return Err("API Key 格式无效".into());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("无法创建密钥存储目录: {e}"))?;
    }
    let encrypted = dpapi_encrypt_user(trimmed.as_bytes())?;
    let tmp = path.with_extension("dpapi.tmp");
    std::fs::write(&tmp, &encrypted).map_err(|e| format!("无法写入加密密钥文件: {e}"))?;
    if path.exists() {
        let _ = std::fs::remove_file(path);
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("无法保存加密密钥文件: {e}"));
    }
    Ok(())
}

fn load_ai_api_key_at(path: &Path) -> Result<String, String> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(String::new()),
        Err(e) => return Err(format!("无法读取密钥文件: {e}")),
    };
    if !meta.is_file() || meta.file_type().is_symlink() || meta.len() > MAX_AI_KEY_BLOB_BYTES as u64
    {
        return Ok(String::new());
    }
    let blob = std::fs::read(path).map_err(|e| format!("无法读取密钥文件: {e}"))?;
    if blob.is_empty() {
        return Ok(String::new());
    }
    match dpapi_decrypt_user(&blob) {
        Ok(bytes) => Ok(String::from_utf8(bytes)
            .map(|s| s.trim().to_string())
            .unwrap_or_default()),
        // Graceful fallback if encrypted under another Windows account/machine (e.g. moved portable copy)
        Err(_) => Ok(String::new()),
    }
}

#[tauri::command]
pub fn load_saved_ai_api_key() -> Result<String, String> {
    load_ai_api_key_at(&ai_key_store_path())
}

#[tauri::command]
pub fn save_ai_api_key(api_key: String) -> Result<(), String> {
    save_ai_api_key_at(&ai_key_store_path(), &api_key)
}
