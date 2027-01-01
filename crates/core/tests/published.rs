//! What the website, the docs and the README say about keeprun.json and the API, compared with
//! the code. The code is the one source: a field or an example that differs fails here.

use keeprun_core::detect::{read_project_file, PROJECT_FILE};
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read(path: &str) -> String {
    std::fs::read_to_string(root().join(path))
        .unwrap_or_else(|e| panic!("{path}: {e}"))
        .replace("\r\n", "\n")
}

/// The texts between `open` and `close`.
fn blocks<'a>(text: &'a str, open: &str, close: &str) -> Vec<&'a str> {
    text.split(open)
        .skip(1)
        .filter_map(|t| t.split_once(close).map(|(b, _)| b))
        .collect()
}

/// Read `text` as a project's keeprun.json, the way Keeprun does.
fn parse(text: &str, name: &str) -> Result<(), String> {
    let dir = std::env::temp_dir().join(format!("keeprun-published-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(PROJECT_FILE), text).unwrap();
    let (file, notes) = read_project_file(&dir);
    let _ = std::fs::remove_dir_all(&dir);
    match file {
        Some(_) if notes.is_empty() => Ok(()),
        _ => Err(notes.join(" ")),
    }
}

#[test]
fn every_keeprun_json_example_is_valid() {
    let mut pages = vec!["README.md".to_string(), "site/index.html".into()];
    for f in std::fs::read_dir(root().join("docs")).unwrap() {
        let name = f.unwrap().file_name().into_string().unwrap();
        if name.ends_with(".md") {
            pages.push(format!("docs/{name}"));
        }
    }
    let mut seen = BTreeSet::new();
    for page in &pages {
        let text = read(page);
        let examples = if page.ends_with(".html") {
            blocks(&text, "<pre><code>", "</code></pre>")
        } else {
            blocks(&text, "```json\n", "```")
        };
        for e in examples {
            // Other files are shown too, such as the settings of an MCP client.
            if !e.trim_start().starts_with('{') || !e.contains("\"run\"") {
                continue;
            }
            if let Err(why) = parse(e, "example") {
                panic!("{page}: {why}\n{e}");
            }
            seen.insert(page.as_str());
        }
    }
    for page in ["site/index.html", "docs/cli.md", "docs/playbook.md"] {
        assert!(seen.contains(page), "no example found in {page}");
    }
}

#[test]
fn the_docs_list_the_fields_of_keeprun_json() {
    // The parser names its fields when it meets one it does not know.
    let error = parse(r#"{ "no-such-field": 1 }"#, "fields").unwrap_err();
    let (_, known) = error.split_once("expected one of").expect(&error);
    let known: BTreeSet<&str> = known.split('`').skip(1).step_by(2).collect();
    let docs = read("docs/cli.md");
    let table = blocks(&docs, "| Field | Meaning | When it runs |\n", "\n\n")[0];
    let listed: BTreeSet<&str> = table
        .lines()
        .skip(1)
        .filter_map(|l| l.split('`').nth(1))
        .collect();
    assert_eq!(listed, known, "docs/cli.md, Project settings file");
}

/// The fields of a struct as its JSON names them, read from the source.
fn fields(sources: &str, name: &str) -> BTreeSet<String> {
    let start = format!("pub struct {name} {{\n");
    let body = blocks(sources, &start, "\n}\n")
        .first()
        .copied()
        .unwrap_or_else(|| panic!("no struct {name}"));
    let mut out = BTreeSet::new();
    let mut attributes = String::new();
    for line in body.lines().map(str::trim) {
        if line.starts_with("#[") {
            attributes.push_str(line);
        } else if let Some((field, kind)) = line
            .strip_prefix("pub ")
            .and_then(|l| l.trim_end_matches(',').split_once(": "))
        {
            if attributes.contains("flatten") {
                out.extend(fields(sources, kind));
            } else if !attributes.contains("serde(skip)") {
                let renamed = blocks(&attributes, "rename = \"", "\"");
                out.insert(renamed.first().copied().unwrap_or(field).to_string());
            }
            attributes.clear();
        }
    }
    out
}

fn snake(variant: &str) -> String {
    let mut out = String::new();
    for c in variant.chars() {
        if c.is_ascii_uppercase() && !out.is_empty() {
            out.push('_');
        }
        out.push(c.to_ascii_lowercase());
    }
    out
}

#[test]
fn the_api_descriptions_have_every_field() {
    let sources = ["model", "update", "issue"]
        .map(|m| read(&format!("crates/core/src/{m}.rs")))
        .join("\n");
    let spec: Value = serde_json::from_str(&read("site/openapi.json")).unwrap();
    let schemas = &spec["components"]["schemas"];
    let docs = read("docs/api.md");
    let mut wrong = vec![];
    for (schema, name) in [
        ("NewApp", "NewApp"),
        ("UpdateApp", "UpdateApp"),
        ("Applied", "Applied"),
        ("UpdateRequest", "Request"),
        ("UpdateRun", "Run"),
        ("Task", "TaskSpec"),
        ("RunTask", "RunTask"),
        ("TaskRun", "TaskRun"),
        ("Stats", "Stats"),
        ("PortUse", "PortUse"),
        ("ProcUse", "ProcUse"),
        ("PortMismatch", "PortMismatch"),
        ("Notice", "Notice"),
        ("MigrationStatus", "MigrationStatus"),
        ("BuildStatus", "BuildStatus"),
        ("HealthStatus", "HealthStatus"),
        ("OutsideCopy", "OutsideCopy"),
        ("EnvFileStatus", "EnvFileStatus"),
        ("AppIssue", "AppIssue"),
        ("IssueReport", "IssueReport"),
        ("LogLine", "LogLine"),
        ("Event", "Event"),
        ("AppView", "AppView"),
    ] {
        let code = fields(&sources, name);
        let listed: BTreeSet<String> = schemas[schema]["properties"]
            .as_object()
            .map(|p| p.keys().cloned().collect())
            .unwrap_or_default();
        for f in code.difference(&listed) {
            wrong.push(format!("site/openapi.json: {schema} lacks {f}"));
        }
        for f in listed.difference(&code) {
            wrong.push(format!(
                "site/openapi.json: {schema} has {f}, the code does not"
            ));
        }
        for f in &code {
            let named = [":", "?:", ", ", "?, ", "}", "?}"].map(|end| format!("{f}{end}"));
            if !named.iter().any(|n| docs.contains(n.as_str())) {
                wrong.push(format!("docs/api.md: {schema} lacks {f}"));
            }
        }
    }

    let kinds: BTreeSet<&str> = blocks(&sources, "EventKind::", ",\n")
        .into_iter()
        .filter_map(|l| l.split_once(" => \"").map(|(_, k)| k.trim_end_matches('"')))
        .collect();
    assert!(kinds.contains("updated"), "{kinds:?}");
    // Events come back from the database by these names.
    for k in &kinds {
        let back = keeprun_core::model::EventKind::parse(k).map(|e| e.as_str());
        assert_eq!(back, Some(*k));
    }
    let listed: BTreeSet<&str> = schemas["Event"]["properties"]["kind"]["enum"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    if listed != kinds {
        wrong.push(format!("site/openapi.json: the event kinds are {kinds:?}"));
    }
    for k in &kinds {
        if !docs.contains(&format!("`{k}`")) {
            wrong.push(format!("docs/api.md: no event kind {k}"));
        }
    }

    let notices: BTreeSet<String> = blocks(&sources, "pub enum NoticeKind {\n", "\n}\n")[0]
        .lines()
        .filter_map(|l| l.trim().strip_suffix(','))
        .filter(|l| !l.starts_with("//"))
        .map(snake)
        .collect();
    let listed: BTreeSet<String> = schemas["Notice"]["properties"]["kind"]["enum"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(String::from))
        .collect();
    if listed != notices {
        wrong.push(format!(
            "site/openapi.json: the notice kinds are {notices:?}"
        ));
    }
    for k in &notices {
        if !docs.contains(&format!("\"{k}\"")) {
            wrong.push(format!("docs/api.md: no notice kind {k}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
