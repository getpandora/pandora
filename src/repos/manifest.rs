//! The Pandora manifest format: how an app finds its latest version (`updates`), which
//! platforms and architectures it supports, and URL templates for its downloads.
//!
//! A manifest never changes when an app releases a new build: `pandora repo update` only
//! rewrites its `version`. Everything else is derived from templates such as
//! `https://example.com/app-{{ version }}-{{ platform }}-{{ arch }}.zip`.

use regex::Regex;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, COOKIE};
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt;
use std::sync::OnceLock;

/// Fields the runtime does not read yet are still parsed, so typos and wrong types fail.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
pub struct Manifest {
    pub description: String,
    /// The app's homepage.
    pub url: String,
    /// Written by `pandora repo update`; a manifest without one is not installable yet.
    #[serde(default)]
    pub version: Option<String>,
    pub updates: Updates,
    /// Supported architectures per platform; a missing platform is unsupported.
    pub platform: BTreeMap<Platform, Support>,
    /// Architecture name (Pandora's, like `x64`, or the system's, like `x86_64`) -> the
    /// text `{{ arch }}` renders as.
    #[serde(default)]
    pub alias: BTreeMap<String, String>,
    #[serde(default)]
    pub download: Option<Download>,
    /// URL template of a checksum file (sha256 or sha512) for each download.
    #[serde(default)]
    pub checksum: Option<PerPlatform>,
    /// Commands the app provides: alias name -> path inside the app's folder (Windows also
    /// tries `.exe`, `.cmd` and `.bat`). `pandora alias use` switches between providers.
    #[serde(default)]
    pub provides: BTreeMap<String, String>,
    #[serde(default)]
    pub depends: Option<OneOrMany>,
    #[serde(default)]
    pub notes: Option<OneOrMany>,
    #[serde(default)]
    pub scripts: BTreeMap<String, OneOrMany>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Updates {
    #[serde(rename = "type")]
    pub kind: UpdateKind,
    pub url: String,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default, rename = "match")]
    pub pattern: Option<String>,
    #[serde(default)]
    pub version_match: Option<String>,
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum UpdateKind {
    Json,
    Xml,
    Raw,
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[serde(rename_all = "lowercase")]
pub enum Platform {
    Windows,
    Linux,
    Mac,
}

impl Platform {
    pub const ALL: [Self; 3] = [Self::Windows, Self::Linux, Self::Mac];

    pub fn name(self) -> &'static str {
        match self {
            Self::Windows => "windows",
            Self::Linux => "linux",
            Self::Mac => "mac",
        }
    }

    /// The platform Pandora runs on.
    pub fn host() -> Self {
        if cfg!(windows) {
            Self::Windows
        } else if cfg!(target_os = "macos") {
            Self::Mac
        } else {
            Self::Linux
        }
    }
}

impl fmt::Display for Platform {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Arch {
    #[serde(rename = "x86")]
    X86,
    #[serde(rename = "x64")]
    X64,
    #[serde(rename = "arm64")]
    Arm64,
}

impl Arch {
    pub const ALL: [Self; 3] = [Self::X86, Self::X64, Self::Arm64];

    pub fn name(self) -> &'static str {
        match self {
            Self::X86 => "x86",
            Self::X64 => "x64",
            Self::Arm64 => "arm64",
        }
    }

    /// Other names systems and vendors use for this architecture.
    pub fn system_names(self) -> &'static [&'static str] {
        match self {
            Self::X86 => &["i386", "i686", "ia32"],
            Self::X64 => &["x86_64", "amd64"],
            Self::Arm64 => &["aarch64", "armv8"],
        }
    }

    /// The architecture an alias key names, by Pandora's name or a system name.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|arch| {
            arch.name().eq_ignore_ascii_case(name)
                || arch
                    .system_names()
                    .iter()
                    .any(|system| system.eq_ignore_ascii_case(name))
        })
    }

    /// The architecture Pandora runs on.
    pub fn host() -> Self {
        if cfg!(target_arch = "x86") {
            Self::X86
        } else if cfg!(target_arch = "aarch64") {
            Self::Arm64
        } else {
            Self::X64
        }
    }
}

impl fmt::Display for Arch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// `false`, `true` (every architecture) or a list of architectures.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum Support {
    Flag(bool),
    Architectures(Vec<Arch>),
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum PerPlatform {
    All(String),
    Each(BTreeMap<Platform, String>),
}

/// `download`: a URL template, one per platform, or `{ "url": <either>, "headers": {..},
/// "cookies": {..} }` when the site needs more than a plain request.
#[derive(Debug, Clone, Deserialize)]
#[serde(from = "DownloadForm")]
pub struct Download {
    pub url: PerPlatform,
    /// Extra request headers for the download and its checksum file.
    pub headers: BTreeMap<String, String>,
    /// Cookies (name -> value) for the download and its checksum file, for example a
    /// license acceptance the site wants before it serves the file.
    pub cookies: BTreeMap<String, String>,
}

impl Download {
    /// The headers sent with the download and checksum requests; see [`request_headers`].
    pub fn request_headers(&self) -> Result<HeaderMap, String> {
        request_headers("download.", &self.headers, &self.cookies)
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum DownloadForm {
    Url(PerPlatform),
    Request(DownloadRequest),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DownloadRequest {
    url: PerPlatform,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    #[serde(default)]
    cookies: BTreeMap<String, String>,
}

impl From<DownloadForm> for Download {
    fn from(form: DownloadForm) -> Self {
        match form {
            DownloadForm::Url(url) => Self {
                url,
                headers: BTreeMap::new(),
                cookies: BTreeMap::new(),
            },
            DownloadForm::Request(request) => Self {
                url: request.url,
                headers: request.headers,
                cookies: request.cookies,
            },
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum OneOrMany {
    One(String),
    Many(Vec<String>),
}

impl OneOrMany {
    pub fn lines(&self) -> Vec<String> {
        match self {
            Self::One(line) => vec![line.clone()],
            Self::Many(lines) => lines.clone(),
        }
    }
}

impl Manifest {
    pub fn parse(value: &Value) -> Result<Self, String> {
        serde_json::from_value(value.clone()).map_err(|error| format!("invalid manifest: {error}"))
    }

    /// Architectures supported on `platform`.
    pub fn architectures(&self, platform: Platform) -> Vec<Arch> {
        match self.platform.get(&platform) {
            None | Some(Support::Flag(false)) => Vec::new(),
            Some(Support::Flag(true)) => Arch::ALL.to_vec(),
            Some(Support::Architectures(list)) => list.clone(),
        }
    }

    pub fn supports(&self, platform: Platform, arch: Arch) -> bool {
        self.architectures(platform).contains(&arch)
    }

    /// Every supported `(platform, arch)` pair.
    pub fn targets(&self) -> Vec<(Platform, Arch)> {
        Platform::ALL
            .into_iter()
            .flat_map(|platform| {
                self.architectures(platform)
                    .into_iter()
                    .map(move |arch| (platform, arch))
            })
            .collect()
    }

    /// `alias` keys that name `arch`; Pandora's own name first.
    fn alias_keys(&self, arch: Arch) -> Vec<&str> {
        let mut keys: Vec<&str> = self
            .alias
            .keys()
            .map(String::as_str)
            .filter(|key| Arch::from_name(key) == Some(arch))
            .collect();
        keys.sort_by_key(|key| !key.eq_ignore_ascii_case(arch.name()));
        keys
    }

    /// What `{{ arch }}` renders as for `arch`.
    pub fn arch_text(&self, arch: Arch) -> String {
        self.alias_keys(arch)
            .first()
            .map_or_else(|| arch.name().to_string(), |key| self.alias[*key].clone())
    }

    /// Problems in `alias`: unknown names, several names for one architecture, and
    /// aliases for architectures no platform supports.
    pub fn alias_issues(&self) -> Vec<String> {
        let mut issues = Vec::new();
        for key in self.alias.keys() {
            if Arch::from_name(key).is_none() {
                issues.push(format!("alias '{key}' is not an architecture name"));
            }
        }
        let supported: Vec<Arch> = self.targets().into_iter().map(|(_, arch)| arch).collect();
        for arch in Arch::ALL {
            let keys = self.alias_keys(arch);
            if keys.len() > 1 {
                issues.push(format!(
                    "alias {} all name {arch}; '{}' is used",
                    keys.iter()
                        .map(|key| format!("'{key}'"))
                        .collect::<Vec<_>>()
                        .join(", "),
                    keys[0]
                ));
            }
            if !keys.is_empty() && !supported.contains(&arch) {
                issues.push(format!("alias for {arch}, which no platform supports"));
            }
        }
        issues
    }

    /// The download URL and optional checksum URL for one target and version.
    pub fn artifact(
        &self,
        platform: Platform,
        arch: Arch,
        version: &str,
    ) -> Result<(String, Option<String>), String> {
        if !self.supports(platform, arch) {
            return Err(format!("{platform}/{arch} is not supported"));
        }
        let template = self
            .download
            .as_ref()
            .and_then(|download| download.url.for_platform(platform))
            .ok_or_else(|| format!("no download is declared for {platform}"))?;
        let mut variables = BTreeMap::new();
        variables.insert("version".to_string(), version.to_string());
        variables.insert("platform".to_string(), platform.name().to_string());
        variables.insert("arch".to_string(), self.arch_text(arch));
        let url = render(template, &variables)?;
        variables.insert("url".to_string(), url.clone());
        let checksum = self
            .checksum
            .as_ref()
            .and_then(|checksum| checksum.for_platform(platform))
            .map(|template| render(template, &variables))
            .transpose()?;
        Ok((url, checksum))
    }
}

impl PerPlatform {
    pub fn for_platform(&self, platform: Platform) -> Option<&str> {
        match self {
            Self::All(template) => Some(template),
            Self::Each(templates) => templates.get(&platform).map(String::as_str),
        }
    }

    pub fn templates(&self) -> Vec<&str> {
        match self {
            Self::All(template) => vec![template],
            Self::Each(templates) => templates.values().map(String::as_str).collect(),
        }
    }
}

/// The platform and architecture Pandora runs on.
pub fn host_target() -> (Platform, Arch) {
    (Platform::host(), Arch::host())
}

// ---------------------------------------------------------------------------------------
// Templates: `{{ name | filter('arg') | filter }}`.

/// Variables a template may use, besides captures from `updates.match`.
pub const TEMPLATE_VARIABLES: [&str; 4] = ["version", "platform", "arch", "url"];

pub fn render(template: &str, variables: &BTreeMap<String, String>) -> Result<String, String> {
    let mut output = String::new();
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        output.push_str(&rest[..start]);
        let end = rest[start..]
            .find("}}")
            .ok_or_else(|| format!("unclosed '{{{{' in template '{template}'"))?;
        output.push_str(&evaluate(&rest[start + 2..start + end], variables)?);
        rest = &rest[start + end + 2..];
    }
    output.push_str(rest);
    Ok(output)
}

/// Variable names a template refers to.
pub fn template_variables(template: &str) -> Result<Vec<String>, String> {
    let mut names = Vec::new();
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        let end = rest[start..]
            .find("}}")
            .ok_or_else(|| format!("unclosed '{{{{' in template '{template}'"))?;
        let expression = &rest[start + 2..start + end];
        let (name, filters) = split_pipes(expression)?;
        for filter in filters {
            parse_filter(&filter)?;
        }
        names.push(name);
        rest = &rest[start + end + 2..];
    }
    Ok(names)
}

fn evaluate(expression: &str, variables: &BTreeMap<String, String>) -> Result<String, String> {
    let (name, filters) = split_pipes(expression)?;
    let mut value = variables
        .get(&name)
        .cloned()
        .ok_or_else(|| format!("unknown template variable '{name}'"))?;
    for filter in filters {
        let (filter, arguments) = parse_filter(&filter)?;
        value = match (filter.as_str(), arguments.as_slice()) {
            ("lower", []) => value.to_lowercase(),
            ("upper", []) => value.to_uppercase(),
            ("trim", []) => value.trim().to_string(),
            ("replace", [from, to]) => value.replace(from.as_str(), to),
            ("regex", [pattern]) => {
                let regex = compile_pattern(pattern)?;
                let captures = regex
                    .captures(&value)
                    .ok_or_else(|| format!("regex('{pattern}') does not match '{value}'"))?;
                captures
                    .name("version")
                    .or_else(|| captures.get(0))
                    .map(|found| found.as_str().to_string())
                    .unwrap_or_default()
            }
            _ => return Err(format!("unknown template filter '{filter}'")),
        };
    }
    Ok(value)
}

/// Splits `name | a('x|y') | b` on pipes outside quotes.
fn split_pipes(expression: &str) -> Result<(String, Vec<String>), String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut quote = None;
    for character in expression.chars() {
        match (quote, character) {
            (None, '\'' | '"') => {
                quote = Some(character);
                current.push(character);
            }
            (Some(open), _) if open == character => {
                quote = None;
                current.push(character);
            }
            (None, '|') => parts.push(std::mem::take(&mut current)),
            _ => current.push(character),
        }
    }
    parts.push(current);
    let mut parts = parts.into_iter().map(|part| part.trim().to_string());
    let name = parts.next().unwrap_or_default();
    if !valid_identifier(&name) {
        return Err(format!(
            "invalid template expression '{{{{{expression}}}}}'"
        ));
    }
    Ok((name, parts.collect()))
}

fn parse_filter(filter: &str) -> Result<(String, Vec<String>), String> {
    let Some(open) = filter.find('(') else {
        return Ok((filter.to_string(), Vec::new()));
    };
    let name = filter[..open].trim().to_string();
    let inner = filter[open + 1..]
        .strip_suffix(')')
        .ok_or_else(|| format!("unclosed '(' in filter '{filter}'"))?;
    let mut arguments = Vec::new();
    let mut chars = inner.chars().peekable();
    loop {
        while chars.next_if(|c| c.is_whitespace() || *c == ',').is_some() {}
        let Some(quote) = chars.next() else { break };
        if quote != '\'' && quote != '"' {
            return Err(format!("filter arguments must be quoted in '{filter}'"));
        }
        let mut argument = String::new();
        loop {
            match chars.next() {
                Some(c) if c == quote => break,
                Some(c) => argument.push(c),
                None => return Err(format!("unclosed quote in filter '{filter}'")),
            }
        }
        arguments.push(argument);
    }
    Ok((name, arguments))
}

fn valid_identifier(name: &str) -> bool {
    !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Compiles a pattern. `(name:...)` is shorthand for the named group `(?P<name>...)`.
pub fn compile_pattern(pattern: &str) -> Result<Regex, String> {
    static SHORTHAND: OnceLock<Regex> = OnceLock::new();
    let shorthand = SHORTHAND.get_or_init(|| {
        Regex::new(r"(^|[^\\])\(([A-Za-z_][A-Za-z0-9_]*):").expect("valid shorthand regex")
    });
    let expanded = shorthand.replace_all(pattern, "$1(?P<$2>");
    Regex::new(&expanded).map_err(|error| format!("invalid pattern '{pattern}': {error}"))
}

// ---------------------------------------------------------------------------------------
// Version discovery.

/// Finds the latest version from a fetched `updates` document.
pub fn extract_version(updates: &Updates, body: &str) -> Result<String, String> {
    let text = match updates.kind {
        UpdateKind::Raw => body.to_string(),
        UpdateKind::Json => {
            let document: Value = serde_json::from_str(body.trim_start_matches('\u{feff}'))
                .map_err(|error| format!("updates document is not JSON: {error}"))?;
            let mut value = &document;
            for segment in path_segments(updates.path.as_deref(), true) {
                value = match value {
                    Value::Array(items) => segment.parse::<usize>().ok().and_then(|i| items.get(i)),
                    other => other.get(segment),
                }
                .ok_or_else(|| format!("updates path '{segment}' was not found"))?;
            }
            match value {
                Value::String(text) => text.clone(),
                Value::Number(number) => number.to_string(),
                other => return Err(format!("updates path points to {other}, not a version")),
            }
        }
        UpdateKind::Xml => {
            let document = roxmltree::Document::parse(body.trim_start_matches('\u{feff}'))
                .map_err(|error| format!("updates document is not XML: {error}"))?;
            let mut node = document.root_element();
            let mut segments = path_segments(updates.path.as_deref(), false).into_iter();
            if let Some(first) = segments.next() {
                if node.tag_name().name() != first {
                    return Err(format!("updates path '{first}' was not found"));
                }
            }
            for segment in segments {
                node = node
                    .children()
                    .find(|child| child.is_element() && child.tag_name().name() == segment)
                    .ok_or_else(|| format!("updates path '{segment}' was not found"))?;
            }
            node.text().unwrap_or_default().trim().to_string()
        }
    };

    let mut variables = BTreeMap::new();
    let mut found = text.trim().to_string();
    if let Some(pattern) = &updates.pattern {
        let regex = compile_pattern(pattern)?;
        let captures = regex
            .captures(&text)
            .ok_or_else(|| format!("updates match '{pattern}' found nothing"))?;
        for name in regex.capture_names().flatten() {
            if let Some(value) = captures.name(name) {
                variables.insert(name.to_string(), value.as_str().to_string());
            }
        }
        found = captures
            .name("version")
            .or_else(|| captures.get(0))
            .map(|value| value.as_str().to_string())
            .unwrap_or_default();
    }
    if let Some(template) = &updates.version_match {
        variables.insert("match".to_string(), found.clone());
        found = render(template, &variables)?;
    }
    normalize_version(&found)
}

fn path_segments(path: Option<&str>, json: bool) -> Vec<&str> {
    path.unwrap_or_default()
        .split(|c| c == '\\' || c == '/' || (json && c == '.'))
        .filter(|segment| !segment.is_empty())
        .collect()
}

/// Trims whitespace and a leading `v`, then checks the version is safe to use in paths.
pub fn normalize_version(found: &str) -> Result<String, String> {
    let found = found.trim();
    let version = match found.strip_prefix(['v', 'V']) {
        Some(rest) if rest.starts_with(|c: char| c.is_ascii_digit()) => rest,
        _ => found,
    };
    if valid_version(version) {
        Ok(version.to_string())
    } else {
        Err(format!("'{found}' is not a usable version"))
    }
}

pub fn valid_version(version: &str) -> bool {
    static VERSION: OnceLock<Regex> = OnceLock::new();
    VERSION
        .get_or_init(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9.+_-]*$").expect("valid version regex"))
        .is_match(version)
}

/// Headers that describe the connection or the body; reqwest sets them itself.
const RESERVED_HEADERS: [&str; 8] = [
    "host",
    "content-length",
    "transfer-encoding",
    "connection",
    "keep-alive",
    "te",
    "trailer",
    "upgrade",
];

/// Turns a manifest's `headers` and `cookies` (`prefix` is where they are, for messages)
/// into request headers. Cookies go into one `Cookie` header; a `Cookie` entry in
/// `headers` is refused so there is one place for them. reqwest drops `Cookie` and
/// `Authorization` when a redirect leaves the requested host.
pub fn request_headers(
    prefix: &str,
    headers: &BTreeMap<String, String>,
    cookies: &BTreeMap<String, String>,
) -> Result<HeaderMap, String> {
    let mut map = HeaderMap::new();
    for (name, value) in headers {
        let header = HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| format!("{prefix}headers: '{name}' is not a valid header name"))?;
        if header == COOKIE {
            return Err(format!("{prefix}headers: put cookies in '{prefix}cookies'"));
        }
        if RESERVED_HEADERS.contains(&header.as_str()) {
            return Err(format!(
                "{prefix}headers: '{name}' cannot be set by a manifest"
            ));
        }
        let value = HeaderValue::from_str(value)
            .map_err(|_| format!("{prefix}headers: the value of '{name}' is not valid"))?;
        map.insert(header, value);
    }
    if !cookies.is_empty() {
        let mut pairs = Vec::with_capacity(cookies.len());
        for (name, value) in cookies {
            if name.is_empty() || HeaderName::from_bytes(name.as_bytes()).is_err() {
                return Err(format!(
                    "{prefix}cookies: '{name}' is not a valid cookie name"
                ));
            }
            // cookie-octet (RFC 6265): visible ASCII except '"', ',', ';' and '\'.
            if !value.bytes().all(
                |byte| matches!(byte, 0x21 | 0x23..=0x2B | 0x2D..=0x3A | 0x3C..=0x5B | 0x5D..=0x7E),
            ) {
                return Err(format!(
                    "{prefix}cookies: the value of '{name}' has characters a cookie cannot hold"
                ));
            }
            pairs.push(format!("{name}={value}"));
        }
        let value = HeaderValue::from_str(&pairs.join("; ")).expect("checked cookie characters");
        map.insert(COOKIE, value);
    }
    Ok(map)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn updates(value: Value) -> Updates {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn samples_parse() {
        for sample in [
            include_str!("../../sample0.json"),
            include_str!("../../sample1.json"),
            include_str!("../../sample2.json"),
            include_str!("../../sample3.json"),
        ] {
            Manifest::parse(&serde_json::from_str(sample).unwrap()).unwrap();
        }
    }

    #[test]
    fn xml_json_and_raw_versions() {
        let xml = updates(json!({
            "type": "xml", "url": "https://x.invalid", "path": "Latest\\Version",
            "match": "^v(\\d+\\.){2}(\\d)$"
        }));
        let body = "<Latest><Name>a</Name><Version>v1.2.3</Version></Latest>";
        assert_eq!(extract_version(&xml, body).unwrap(), "1.2.3");

        let json_updates =
            updates(json!({ "type": "json", "url": "https://x.invalid", "path": "data.0.tag" }));
        assert_eq!(
            extract_version(&json_updates, r#"{"data":[{"tag":"v2.0"}]}"#).unwrap(),
            "2.0"
        );

        let raw = updates(json!({
            "type": "raw", "url": "https://x.invalid",
            "match": "<a href=\"(url:.+)\">",
            "version_match": "{{ url | regex('v(\\d\\.){2}(\\d)') }}"
        }));
        let page = r#"<a href="https://x.invalid/app-v1.4.7.zip">"#;
        assert_eq!(extract_version(&raw, page).unwrap(), "1.4.7");
    }

    #[test]
    fn templates_render_filters_and_aliases() {
        let manifest = Manifest::parse(&json!({
            "description": "d", "url": "https://x.invalid",
            "updates": { "type": "raw", "url": "https://x.invalid" },
            "platform": { "windows": ["x64"], "linux": true },
            "alias": { "x86_64": "amd64" },
            "download": { "windows": "https://x.invalid/{{ version | replace('.', '_') }}-{{ arch }}.zip" },
            "checksum": "{{ url }}.sha256"
        }))
        .unwrap();
        let (url, checksum) = manifest
            .artifact(Platform::Windows, Arch::X64, "1.2")
            .unwrap();
        assert_eq!(url, "https://x.invalid/1_2-amd64.zip");
        assert_eq!(checksum.unwrap(), "https://x.invalid/1_2-amd64.zip.sha256");
        assert!(manifest
            .artifact(Platform::Windows, Arch::Arm64, "1.2")
            .is_err());
        assert!(
            manifest
                .artifact(Platform::Linux, Arch::X64, "1.2")
                .is_err(),
            "no linux download"
        );
        assert!(manifest.artifact(Platform::Mac, Arch::X64, "1.2").is_err());
        assert!(render("{{ nope }}", &BTreeMap::new()).is_err());
    }

    #[test]
    fn aliases_prefer_pandora_names_and_report_conflicts() {
        let sample1 =
            Manifest::parse(&serde_json::from_str(include_str!("../../sample1.json")).unwrap())
                .unwrap();
        assert_eq!(sample1.arch_text(Arch::X64), "amd64");
        assert_eq!(sample1.arch_text(Arch::X86), "x86");
        let issues = sample1.alias_issues();
        assert!(
            issues
                .iter()
                .any(|i| i.contains("'x64', 'x86_64' all name x64")),
            "{issues:?}"
        );
        assert!(
            issues.iter().any(|i| i.contains("alias for arm64")),
            "{issues:?}"
        );

        let sample0 =
            Manifest::parse(&serde_json::from_str(include_str!("../../sample0.json")).unwrap())
                .unwrap();
        assert_eq!(sample0.arch_text(Arch::X64), "x86", "x86_64 names x64");
        assert_eq!(sample0.targets().len(), 4);
        assert!(Manifest::parse(&json!({
            "description": "d", "url": "https://x.invalid",
            "updates": { "type": "raw", "url": "https://x.invalid" },
            "platform": { "windows": ["sparc"] }
        }))
        .is_err());
    }

    #[test]
    fn versions_must_be_path_safe() {
        assert!(normalize_version("../1.0").is_err());
        assert!(normalize_version("1.0/../x").is_err());
        assert_eq!(normalize_version(" V3.1 ").unwrap(), "3.1");
    }

    #[test]
    fn download_accepts_headers_and_cookies() {
        let mut value = json!({
            "description": "d", "url": "https://example.com/",
            "updates": { "type": "raw", "url": "https://example.com/v" },
            "platform": { "linux": true },
            "download": "https://example.com/{{ version }}.zip"
        });
        let plain = Manifest::parse(&value).unwrap().download.unwrap();
        assert!(plain.request_headers().unwrap().is_empty());

        value["download"] = json!({
            "url": { "linux": "https://example.com/{{ version }}.tar.gz" },
            "headers": { "Referer": "https://example.com/downloads", "X-Token": "abc" },
            "cookies": { "license": "accepted", "region": "eu" }
        });
        let manifest = Manifest::parse(&value).unwrap();
        let headers = manifest
            .download
            .as_ref()
            .unwrap()
            .request_headers()
            .unwrap();
        assert_eq!(headers["referer"], "https://example.com/downloads");
        assert_eq!(headers["x-token"], "abc");
        assert_eq!(headers["cookie"], "license=accepted; region=eu");
        let (url, _) = manifest
            .artifact(Platform::Linux, Arch::X64, "2.0")
            .unwrap();
        assert_eq!(url, "https://example.com/2.0.tar.gz");

        value["download"]["unknown"] = json!(1);
        assert!(
            Manifest::parse(&value).is_err(),
            "unknown download keys are refused"
        );
    }

    #[test]
    fn unsafe_headers_and_cookies_are_refused() {
        let refuse = |headers: Value, cookies: Value| {
            let headers: BTreeMap<String, String> = serde_json::from_value(headers).unwrap();
            let cookies: BTreeMap<String, String> = serde_json::from_value(cookies).unwrap();
            request_headers("download.", &headers, &cookies).unwrap_err()
        };
        assert!(refuse(json!({ "Host": "evil.example" }), json!({})).contains("cannot be set"));
        assert!(refuse(json!({ "Cookie": "a=b" }), json!({})).contains("download.cookies"));
        assert!(refuse(json!({ "Bad Name": "x" }), json!({})).contains("not a valid header name"));
        assert!(refuse(json!({ "X-A": "line\r\nInjected: 1" }), json!({})).contains("not valid"));
        assert!(refuse(json!({}), json!({ "a": "b; c=d" })).contains("cannot hold"));
        assert!(refuse(json!({}), json!({ "a=b": "c" })).contains("cookie name"));
    }
}
