//! The phone never backs up its data (T10.8j, PLAN 3.9): `allowBackup="false"` on the
//! application, and both rule files Android reads (`fullBackupContent` up to Android 11,
//! `dataExtractionRules` from 12, where `allowBackup="false"` alone does not stop a
//! device-to-device transfer) exclude every domain for cloud backup and device transfer.
//! `cargo xtask android build` checks the merged release manifest the same way.

use std::collections::BTreeMap;

use super::read;

/// Every storage domain Android's backup rules know (the full-backup-content and
/// data-extraction-rules syntax, developer.android.com/identity/data/autobackup).
pub(super) const DOMAINS: [&str; 9] = [
    "root",
    "file",
    "database",
    "sharedpref",
    "external",
    "device_root",
    "device_file",
    "device_database",
    "device_sharedpref",
];

/// One tag of an XML text: its name, whether it closes an element, whether it closes itself,
/// and its attributes.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Tag {
    pub name: String,
    pub closing: bool,
    pub empty: bool,
    pub attrs: BTreeMap<String, String>,
}

/// Every tag of `xml` in order, comments and the XML declaration left out. Fails on text
/// between tags (these files hold none), an unterminated tag or comment, an attribute without a
/// quoted value, and an attribute given twice.
pub(super) fn tags(xml: &str) -> Result<Vec<Tag>, String> {
    let mut out = Vec::new();
    let mut rest = xml;
    loop {
        let Some(open) = rest.find('<') else {
            if !rest.trim().is_empty() {
                return Err(format!("text outside a tag: {:?}", rest.trim()));
            }
            return Ok(out);
        };
        if !rest[..open].trim().is_empty() {
            return Err(format!("text outside a tag: {:?}", rest[..open].trim()));
        }
        rest = &rest[open..];
        if let Some(comment) = rest.strip_prefix("<!--") {
            let end = comment.find("-->").ok_or("unterminated comment")?;
            rest = &comment[end + 3..];
            continue;
        }
        if let Some(decl) = rest.strip_prefix("<?") {
            if !out.is_empty() {
                return Err("a declaration after the first tag".into());
            }
            let end = decl.find("?>").ok_or("unterminated declaration")?;
            rest = &decl[end + 2..];
            continue;
        }
        let end = rest.find('>').ok_or("unterminated tag")?;
        let mut body = &rest[1..end];
        rest = &rest[end + 1..];
        let closing = body.starts_with('/');
        if closing {
            body = &body[1..];
        }
        let empty = body.ends_with('/');
        if empty {
            body = &body[..body.len() - 1];
        }
        let name_end = body.find(char::is_whitespace).unwrap_or(body.len());
        let name = body[..name_end].to_owned();
        if name.is_empty() {
            return Err("a tag without a name".into());
        }
        let mut attrs = BTreeMap::new();
        let mut a = body[name_end..].trim_start();
        while !a.is_empty() {
            let eq = a
                .find('=')
                .ok_or_else(|| format!("attribute without a value in <{name}>"))?;
            let key = a[..eq].trim().to_owned();
            let value = a[eq + 1..].trim_start();
            let quote = value
                .chars()
                .next()
                .filter(|c| *c == '"' || *c == '\'')
                .ok_or_else(|| format!("unquoted attribute {key} in <{name}>"))?;
            let close = value[1..]
                .find(quote)
                .ok_or_else(|| format!("unterminated attribute {key} in <{name}>"))?;
            if key.is_empty() || key.contains(char::is_whitespace) {
                return Err(format!("a bad attribute name in <{name}>"));
            }
            if attrs
                .insert(key.clone(), value[1..=close].to_owned())
                .is_some()
            {
                return Err(format!("attribute {key} twice in <{name}>"));
            }
            a = value[close + 2..].trim_start();
        }
        if closing && (empty || !attrs.is_empty()) {
            return Err(format!("a malformed closing tag </{name}>"));
        }
        out.push(Tag {
            name,
            closing,
            empty,
            attrs,
        });
    }
}

fn open(name: &str) -> Tag {
    Tag {
        name: name.to_owned(),
        closing: false,
        empty: false,
        attrs: BTreeMap::new(),
    }
}

fn close(name: &str) -> Tag {
    Tag {
        closing: true,
        ..open(name)
    }
}

/// `<exclude domain=".." path="." />` for every domain: the whole of each.
fn exclude_everything() -> Vec<Tag> {
    DOMAINS
        .iter()
        .map(|domain| Tag {
            name: "exclude".to_owned(),
            closing: false,
            empty: true,
            attrs: BTreeMap::from([
                ("domain".to_owned(), (*domain).to_owned()),
                ("path".to_owned(), ".".to_owned()),
            ]),
        })
        .collect()
}

/// The app's rule file for Android 8 to 11 (`android:fullBackupContent`). Its name is one no
/// library uses, so no library's qualified copy (`res/xml-v..`) can replace it.
pub(super) const BACKUP_RULES: &str = "earshot_no_backup_rules";
/// The app's rule file from Android 12 (`android:dataExtractionRules`), named the same way.
pub(super) const EXTRACTION_RULES: &str = "earshot_no_backup_extraction";

fn rules_file(name: &str) -> String {
    read(&format!("gen/android/app/src/main/res/xml/{name}.xml"))
}

/// What [`BACKUP_RULES`] must hold, tag for tag.
pub(super) fn expected_backup_rules() -> Vec<Tag> {
    let mut t = vec![open("full-backup-content")];
    t.extend(exclude_everything());
    t.push(close("full-backup-content"));
    t
}

/// What [`EXTRACTION_RULES`] must hold, tag for tag: every domain excluded from cloud backup,
/// device transfer and the transfer to iOS (Android 16 QPR2), since a mode with no rules is
/// fully enabled.
pub(super) fn expected_extraction_rules() -> Vec<Tag> {
    let mut t = vec![open("data-extraction-rules")];
    for section in ["cloud-backup", "device-transfer"] {
        t.push(open(section));
        t.extend(exclude_everything());
        t.push(close(section));
    }
    t.push(Tag {
        attrs: BTreeMap::from([("platform".to_owned(), "ios".to_owned())]),
        ..open("cross-platform-transfer")
    });
    t.extend(exclude_everything());
    t.push(close("cross-platform-transfer"));
    t.push(close("data-extraction-rules"));
    t
}

fn manifest_application() -> BTreeMap<String, String> {
    let manifest = read("gen/android/app/src/main/AndroidManifest.xml");
    let apps: Vec<Tag> = tags(&manifest)
        .unwrap()
        .into_iter()
        .filter(|t| t.name == "application" && !t.closing)
        .collect();
    assert_eq!(apps.len(), 1);
    apps.into_iter().next().unwrap().attrs
}

#[test]
fn pins_the_app_never_allows_backup() {
    let app = manifest_application();
    assert_eq!(app["android:allowBackup"], "false");
    // Android 8 to 11 read fullBackupContent, 12 and later dataExtractionRules.
    assert_eq!(
        app["android:fullBackupContent"],
        format!("@xml/{BACKUP_RULES}")
    );
    assert_eq!(
        app["android:dataExtractionRules"],
        format!("@xml/{EXTRACTION_RULES}")
    );
    // No agent of its own, nothing that turns full backup back on, and no merger instruction
    // (`tools:replace` and the like) on the application.
    for key in ["android:backupAgent", "android:fullBackupOnly"] {
        assert!(!app.contains_key(key), "{key}");
    }
    assert!(
        app.keys().all(|k| !k.starts_with("tools:")),
        "{:?}",
        app.keys()
    );
    // The manifest's only merger instructions are the two removals of WorkManager's foreground
    // service and diagnostics receiver (T10.8vb, the coordinator 2026-11-30; pinned in
    // `background`), never one on the application; `cargo xtask android build` checks the
    // merged release manifest keeps none.
    let manifest = read("gen/android/app/src/main/AndroidManifest.xml");
    assert_eq!(
        merger_instructions(&manifest),
        ["tools:node=\"remove\"", "tools:node=\"remove\""]
    );
}

/// Every `tools:` attribute of an XML text with its value, however it is preceded (a space, a
/// line break, a tab or nothing), the `xmlns:tools` declaration aside.
pub(super) fn merger_instructions(xml: &str) -> Vec<&str> {
    xml.match_indices("tools:")
        .filter(|(at, _)| !xml[..*at].ends_with("xmlns:"))
        .map(|(at, _)| {
            let rest = &xml[at..];
            let end = rest
                .find('"')
                .and_then(|q| rest[q + 1..].find('"').map(|e| q + e + 2))
                .unwrap_or(rest.len());
            &rest[..end]
        })
        .collect()
}

#[test]
fn pins_merger_instructions_are_found_however_they_are_preceded() {
    assert_eq!(
        merger_instructions(
            "<a xmlns:tools=\"t\"\n\ttools:node=\"remove\" b=\"1\"tools:replace=\"x\"/>"
        ),
        ["tools:node=\"remove\"", "tools:replace=\"x\""]
    );
    assert!(merger_instructions("<a xmlns:tools=\"t\"/>").is_empty());
}

#[test]
fn pins_the_backup_rules_exclude_every_domain() {
    assert_eq!(
        tags(&rules_file(BACKUP_RULES)).unwrap(),
        expected_backup_rules()
    );
}

#[test]
fn pins_the_data_extraction_rules_exclude_every_domain_from_every_section() {
    assert_eq!(
        tags(&rules_file(EXTRACTION_RULES)).unwrap(),
        expected_extraction_rules()
    );
}

#[test]
fn pins_the_rule_parser_refuses_what_these_files_never_hold() {
    // A control for each refusal, so the pins above compare whole files.
    assert!(tags("<a><!-- c --><b x=\"1\" /></a>").is_ok());
    assert!(tags("<a>text</a>").is_err());
    assert!(tags("<a x=\"1\" x=\"2\">").is_err());
    assert!(tags("<a x=1>").is_err());
    assert!(tags("<a x=\"1>").is_err());
    assert!(tags("<a><!-- c </a>").is_err());
    assert!(tags("<a></a x=\"1\">").is_err());
    // The real files with a rule added or a section left out no longer compare equal.
    let backup = rules_file(BACKUP_RULES).replacen(
        "<full-backup-content>",
        "<full-backup-content><include domain=\"file\" path=\".\"/>",
        1,
    );
    assert_ne!(tags(&backup).unwrap(), expected_backup_rules());
    let extraction = rules_file(EXTRACTION_RULES);
    let ios = extraction.find("    <cross-platform-transfer").unwrap();
    let end = extraction.find("</cross-platform-transfer>").unwrap();
    let without_ios = format!(
        "{}{}",
        &extraction[..ios],
        &extraction[end + "</cross-platform-transfer>".len()..]
    );
    assert_ne!(tags(&without_ios).unwrap(), expected_extraction_rules());
}
