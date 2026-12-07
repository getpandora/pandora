//! Manifest analysis (`pandora validate`, `pandora repo check`) and its reports.

use super::manifest::{self, Manifest, Platform, TEMPLATE_VARIABLES};
use serde::Serialize;
use serde_json::Value;
use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Error,
    Warning,
}

impl Severity {
    pub fn name(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warning => "warning",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Issue {
    pub app: String,
    pub severity: Severity,
    pub message: String,
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub repository: String,
    pub generated: String,
    pub manifests: usize,
    pub errors: usize,
    pub warnings: usize,
    pub issues: Vec<Issue>,
}

impl Report {
    pub fn new(repository: &str, manifests: usize, mut issues: Vec<Issue>) -> Self {
        issues.sort_by(|a, b| a.app.cmp(&b.app).then(a.severity.cmp(&b.severity)));
        let errors = issues
            .iter()
            .filter(|i| i.severity == Severity::Error)
            .count();
        Self {
            repository: repository.to_string(),
            generated: utc_now(),
            manifests,
            errors,
            warnings: issues.len() - errors,
            issues,
        }
    }
}

fn schema() -> &'static jsonschema::Validator {
    static SCHEMA: OnceLock<jsonschema::Validator> = OnceLock::new();
    SCHEMA.get_or_init(|| {
        let schema: Value = serde_json::from_str(include_str!("../../schema.json"))
            .expect("bundled schema is JSON");
        jsonschema::draft7::new(&schema).expect("bundled schema is a valid Draft 7 schema")
    })
}

/// Every problem found in one manifest.
pub fn analyze(app: &str, value: &Value) -> Vec<Issue> {
    let mut issues = Vec::new();
    let mut push = |severity, message: String| {
        issues.push(Issue {
            app: app.to_string(),
            severity,
            message,
        })
    };
    if !crate::repos::valid_name(app) {
        push(Severity::Error, format!("'{app}' is not a valid app name"));
    }
    for error in schema().iter_errors(value) {
        let path = error.instance_path().to_string();
        let path = if path.is_empty() {
            "/".to_string()
        } else {
            path
        };
        push(Severity::Error, format!("schema: {path}: {error}"));
    }
    let Ok(manifest) = Manifest::parse(value) else {
        return issues;
    };

    let mut captures = vec!["match".to_string()];
    if let Some(pattern) = &manifest.updates.pattern {
        match manifest::compile_pattern(pattern) {
            Ok(regex) => captures.extend(regex.capture_names().flatten().map(str::to_string)),
            Err(error) => push(Severity::Error, format!("updates.match: {error}")),
        }
    }
    if let Some(template) = &manifest.updates.version_match {
        check_template(&mut push, "updates.version_match", template, &captures);
    }
    if manifest.updates.kind != manifest::UpdateKind::Raw && manifest.updates.path.is_none() {
        push(
            Severity::Warning,
            "updates.path is empty; the whole document is used".into(),
        );
    }
    let looks_json = manifest.updates.url.to_ascii_lowercase().ends_with(".json");
    if looks_json && manifest.updates.kind == manifest::UpdateKind::Xml {
        push(
            Severity::Warning,
            "updates.url ends with .json but updates.type is 'xml'".into(),
        );
    }

    for (alias, path) in &manifest.provides {
        if !crate::repos::valid_name(alias) {
            push(
                Severity::Error,
                format!("provides: '{alias}' is not a valid command name"),
            );
        } else if crate::apps::aliases::reserved(alias) {
            push(
                Severity::Error,
                format!("provides: '{alias}' is Pandora's own command"),
            );
        }
        if let Err(error) = crate::apps::safe_join(std::path::Path::new("app"), path) {
            push(Severity::Error, format!("provides.{alias}: {error}"));
        }
    }
    for issue in manifest.alias_issues() {
        push(Severity::Warning, issue);
    }
    let targets = manifest.targets();
    if targets.is_empty() {
        push(Severity::Error, "no platform is supported".into());
    }
    match &manifest.download {
        None => push(
            Severity::Warning,
            "no download is declared; the app cannot be installed".into(),
        ),
        Some(download) => {
            if let Err(error) = download.request_headers() {
                push(Severity::Error, error);
            }
            for name in download.headers.keys() {
                if ["authorization", "proxy-authorization"]
                    .contains(&name.to_ascii_lowercase().as_str())
                {
                    push(
                        Severity::Warning,
                        format!("download.headers: '{name}' is readable by everyone who can read this repository"),
                    );
                }
            }
            let urls = &download.url;
            for template in urls.templates() {
                check_template(&mut push, "download", template, &TEMPLATE_VARIABLES[..3]);
            }
            for platform in Platform::ALL {
                let supported = !manifest.architectures(platform).is_empty();
                let declared = urls.for_platform(platform).is_some();
                if supported && !declared {
                    push(
                        Severity::Error,
                        format!("{platform} is supported but has no download"),
                    );
                } else if declared && !supported && matches!(urls, manifest::PerPlatform::Each(_)) {
                    push(
                        Severity::Warning,
                        format!("download for {platform}, which is not supported"),
                    );
                }
            }
            match &manifest.checksum {
                None => push(
                    Severity::Warning,
                    "no checksum is declared; downloads cannot be verified".into(),
                ),
                Some(checksum) => {
                    for template in checksum.templates() {
                        check_template(&mut push, "checksum", template, &TEMPLATE_VARIABLES);
                    }
                }
            }
        }
    }
    match &manifest.version {
        None => push(
            Severity::Warning,
            "no version yet; 'pandora repo update' sets it".into(),
        ),
        Some(version) if !manifest::valid_version(version) => push(
            Severity::Error,
            format!("version '{version}' is not usable"),
        ),
        Some(_) => {}
    }
    for dependency in manifest
        .depends
        .as_ref()
        .map(|d| d.lines())
        .unwrap_or_default()
    {
        if !crate::repos::valid_specification(&dependency) {
            push(
                Severity::Error,
                format!("dependency '{dependency}' is not a valid app name"),
            );
        }
    }
    issues
}

fn check_template<S: AsRef<str>>(
    push: &mut impl FnMut(Severity, String),
    field: &str,
    template: &str,
    allowed: &[S],
) {
    match manifest::template_variables(template) {
        Ok(names) => {
            for name in names {
                if !allowed.iter().any(|allowed| allowed.as_ref() == name) {
                    push(
                        Severity::Error,
                        format!("{field}: unknown variable '{name}'"),
                    );
                }
            }
        }
        Err(error) => push(Severity::Error, format!("{field}: {error}")),
    }
}

// ---------------------------------------------------------------------------------------
// Report formats.

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Format {
    Text,
    Json,
    Xml,
    Html,
    Pdf,
}

pub fn render(report: &Report, format: Format) -> Vec<u8> {
    match format {
        Format::Text => text(report).into_bytes(),
        Format::Json => {
            let mut json = serde_json::to_string_pretty(report).expect("report serializes");
            json.push('\n');
            json.into_bytes()
        }
        Format::Xml => xml(report).into_bytes(),
        Format::Html => html(report).into_bytes(),
        Format::Pdf => pdf(report),
    }
}

fn summary(report: &Report) -> String {
    format!(
        "{} manifest(s), {} error(s), {} warning(s)",
        report.manifests, report.errors, report.warnings
    )
}

fn text(report: &Report) -> String {
    let mut out = String::new();
    for issue in &report.issues {
        out.push_str(&format!(
            "{:<7}  {}: {}\n",
            issue.severity.name(),
            issue.app,
            issue.message
        ));
    }
    out.push_str(&format!(
        "Repository '{}': {}.\n",
        report.repository,
        summary(report)
    ));
    out
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn xml(report: &Report) -> String {
    let mut out = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<report repository=\"{}\" generated=\"{}\" manifests=\"{}\" errors=\"{}\" warnings=\"{}\">\n",
        escape(&report.repository),
        report.generated,
        report.manifests,
        report.errors,
        report.warnings
    );
    for issue in &report.issues {
        out.push_str(&format!(
            "  <issue app=\"{}\" severity=\"{}\">{}</issue>\n",
            escape(&issue.app),
            issue.severity.name(),
            escape(&issue.message)
        ));
    }
    out.push_str("</report>\n");
    out
}

fn html(report: &Report) -> String {
    let rows = if report.issues.is_empty() {
        "<tr><td colspan=\"3\">No issues found.</td></tr>".to_string()
    } else {
        report
            .issues
            .iter()
            .map(|issue| {
                format!(
                    "<tr class=\"{0}\"><td>{0}</td><td>{1}</td><td>{2}</td></tr>",
                    issue.severity.name(),
                    escape(&issue.app),
                    escape(&issue.message)
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    format!(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>Pandora repository report: {name}</title>
<style>
body {{ font-family: system-ui, sans-serif; margin: 2rem; color: #222; }}
table {{ border-collapse: collapse; width: 100%; }}
th, td {{ border-bottom: 1px solid #ddd; padding: .4rem .6rem; text-align: left; vertical-align: top; }}
tr.error td:first-child {{ color: #b00020; font-weight: 600; }}
tr.warning td:first-child {{ color: #8a6d00; font-weight: 600; }}
</style>
</head>
<body>
<h1>Repository report: {name}</h1>
<p>Generated {generated}. {summary}.</p>
<table>
<thead><tr><th>Severity</th><th>App</th><th>Issue</th></tr></thead>
<tbody>
{rows}
</tbody>
</table>
</body>
</html>
"#,
        name = escape(&report.repository),
        generated = report.generated,
        summary = summary(report),
    )
}

/// A plain A4 text document using the built-in Helvetica font.
fn pdf(report: &Report) -> Vec<u8> {
    use pdf_writer::{Content, Name, Pdf, Rect, Ref, Str};

    let mut lines = vec![
        format!("Repository report: {}", report.repository),
        format!("Generated {}. {}.", report.generated, summary(report)),
        String::new(),
    ];
    for issue in &report.issues {
        let line = format!(
            "[{}] {}: {}",
            issue.severity.name(),
            issue.app,
            issue.message
        );
        let chars: Vec<char> = line.chars().collect();
        for (index, chunk) in chars.chunks(100).enumerate() {
            let indent = if index == 0 { "" } else { "    " };
            lines.push(format!("{indent}{}", chunk.iter().collect::<String>()));
        }
    }
    if report.issues.is_empty() {
        lines.push("No issues found.".to_string());
    }

    const PER_PAGE: usize = 54;
    let pages: Vec<&[String]> = lines.chunks(PER_PAGE).collect();
    let catalog = Ref::new(1);
    let tree = Ref::new(2);
    let font = Ref::new(3);
    let page_ids: Vec<Ref> = (0..pages.len())
        .map(|i| Ref::new(4 + 2 * i as i32))
        .collect();

    let mut pdf = Pdf::new();
    pdf.catalog(catalog).pages(tree);
    pdf.pages(tree)
        .kids(page_ids.iter().copied())
        .count(pages.len() as i32);
    pdf.type1_font(font).base_font(Name(b"Helvetica"));
    for (index, page_lines) in pages.iter().enumerate() {
        let page_id = page_ids[index];
        let content_id = Ref::new(page_id.get() + 1);
        let mut page = pdf.page(page_id);
        page.media_box(Rect::new(0.0, 0.0, 595.0, 842.0));
        page.parent(tree);
        page.contents(content_id);
        page.resources().fonts().pair(Name(b"F1"), font);
        drop(page);

        let mut content = Content::new();
        content.begin_text();
        content.set_font(Name(b"F1"), 9.0);
        content.next_line(40.0, 800.0);
        for line in page_lines.iter() {
            let ascii: String = line
                .chars()
                .map(|c| {
                    if c.is_ascii() && !c.is_ascii_control() {
                        c
                    } else {
                        '?'
                    }
                })
                .collect();
            content.show(Str(ascii.as_bytes()));
            content.next_line(0.0, -14.0);
        }
        content.end_text();
        pdf.stream(content_id, &content.finish());
    }
    pdf.finish()
}

/// The current UTC time as RFC 3339 (seconds precision).
fn utc_now() -> String {
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or_default();
    let (days, rest) = (seconds.div_euclid(86_400), seconds.rem_euclid(86_400));
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn samples_have_no_errors() {
        for (index, sample) in [
            include_str!("../../sample0.json"),
            include_str!("../../sample1.json"),
            include_str!("../../sample2.json"),
            include_str!("../../sample3.json"),
        ]
        .iter()
        .enumerate()
        {
            let issues = analyze("sample", &serde_json::from_str(sample).unwrap());
            assert!(
                issues
                    .iter()
                    .all(|issue| issue.severity == Severity::Warning),
                "sample{index}: {issues:?}"
            );
        }
    }

    #[test]
    fn reports_escape_and_render() {
        let issues = analyze("bad", &json!({ "description": "<x>" }));
        assert!(issues.iter().any(|issue| issue.severity == Severity::Error));
        let report = Report::new("r&d", 1, issues);
        let html = String::from_utf8(render(&report, Format::Html)).unwrap();
        assert!(html.contains("r&amp;d") && !html.contains("<x>"));
        let xml = String::from_utf8(render(&report, Format::Xml)).unwrap();
        assert!(roxmltree::Document::parse(&xml).is_ok());
        assert!(render(&report, Format::Pdf).starts_with(b"%PDF-"));
        assert!(utc_now().ends_with('Z'));
    }
}
