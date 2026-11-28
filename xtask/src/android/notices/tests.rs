use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use super::*;

fn tmp(tag: &str) -> PathBuf {
    static N: AtomicU32 = AtomicU32::new(0);
    let d = std::env::temp_dir().join(format!(
        "xtask-android-notices-{tag}-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A zip of stored `entries` (APPNOTE local headers, central directory, end record).
fn zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let (mut out, mut cd) = (Vec::new(), Vec::new());
    for (name, data) in entries {
        let mut crc = flate2::Crc::new();
        crc.update(data);
        let offset = u32::try_from(out.len()).unwrap();
        let n = u16::try_from(name.len()).unwrap();
        let size = u32::try_from(data.len()).unwrap();
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&[0; 8]);
        out.extend_from_slice(&crc.sum().to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&n.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(data);
        cd.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        cd.extend_from_slice(&0x031eu16.to_le_bytes());
        cd.extend_from_slice(&20u16.to_le_bytes());
        cd.extend_from_slice(&[0; 8]);
        cd.extend_from_slice(&crc.sum().to_le_bytes());
        cd.extend_from_slice(&size.to_le_bytes());
        cd.extend_from_slice(&size.to_le_bytes());
        cd.extend_from_slice(&n.to_le_bytes());
        cd.extend_from_slice(&[0; 8]);
        cd.extend_from_slice(&(0o100_644u32 << 16).to_le_bytes());
        cd.extend_from_slice(&offset.to_le_bytes());
        cd.extend_from_slice(name.as_bytes());
    }
    let count = u16::try_from(entries.len()).unwrap();
    let (cd_offset, cd_len) = (
        u32::try_from(out.len()).unwrap(),
        u32::try_from(cd.len()).unwrap(),
    );
    out.extend_from_slice(&cd);
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&cd_len.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

const APACHE_WORDS: &str = "Apache License\nVersion 2.0, January 2004\nhttp://www.apache.org/licenses/\n\
     TERMS AND CONDITIONS FOR USE, REPRODUCTION, AND DISTRIBUTION";

#[test]
fn android_notices_read_gradles_resolved_classpath() {
    let out = "\
------------------------------------------------------------\n\
Project ':app'\n\
------------------------------------------------------------\n\
\n\
universalReleaseRuntimeClasspath - Runtime classpath of '/universalRelease'.\n\
+--- org.example:lib-a:2.0\n\
|    \\--- org.example:lib-b:1.0 -> 1.5\n\
+--- org.example:lib-b:1.2 -> 1.5 (*)\n\
+--- org.example:platform:1.0 (c)\n\
+--- org.example:unresolved:1.0 (n)\n\
+--- org.example:managed -> 3.1\n\
+--- project :plain-project\n\
\\--- project ':tauri-android'\n\
     \\--- org.example:lib-a:2.0 (*)\n\
\n\
(c) - A dependency constraint, not a dependency.\n";
    let (libraries, projects) = parse_gradle_dependencies(out).unwrap();
    let want: BTreeSet<(String, String)> = [
        ("org.example:lib-a", "2.0"),
        ("org.example:lib-b", "1.5"),
        ("org.example:managed", "3.1"),
    ]
    .iter()
    .map(|(c, v)| ((*c).to_owned(), (*v).to_owned()))
    .collect();
    assert_eq!(libraries, want);
    // Gradle 8 quotes a project's path; an older form is read too.
    assert_eq!(
        projects,
        BTreeSet::from([":plain-project".to_owned(), ":tauri-android".to_owned()])
    );
    // Nothing that looks like a listing: refused, never an empty classpath.
    assert!(parse_gradle_dependencies("BUILD SUCCESSFUL\n").is_err());
    assert!(parse_gradle_dependencies("+--- odd\n").is_err());
}

#[test]
fn android_notices_gradle_list_must_be_the_resolved_classpath() {
    let listed: BTreeSet<(String, String)> = GRADLE_LIBRARIES
        .iter()
        .map(|l| (l.coordinate.to_owned(), l.version.to_owned()))
        .collect();
    assert_eq!(
        listed.len(),
        GRADLE_LIBRARIES.len(),
        "a library listed twice"
    );
    let projects: BTreeSet<String> = GRADLE_PROJECTS
        .iter()
        .map(|(p, _)| (*p).to_owned())
        .collect();
    assert_eq!(gradle_problems(&listed, &projects), Vec::<String>::new());
    // A new library, a moved version and a new project are each named.
    let mut moved = listed.clone();
    let first = moved.iter().next().unwrap().clone();
    moved.remove(&first);
    moved.insert((first.0.clone(), "999.0".to_owned()));
    moved.insert(("org.example:new".to_owned(), "1.0".to_owned()));
    let mut more = projects.clone();
    more.insert(":plugin".to_owned());
    let problems = gradle_problems(&moved, &more);
    assert_eq!(problems.len(), 4, "{problems:?}");
    assert!(problems.iter().any(|p| p.contains("org.example:new 1.0")));
    assert!(
        problems
            .iter()
            .any(|p| p.contains(&format!("{} 999.0", first.0)))
    );
    assert!(
        problems
            .iter()
            .any(|p| p.contains(&format!("{} {}", first.0, first.1)))
    );
    assert!(problems.iter().any(|p| p.contains(":plugin")));
}

#[test]
fn android_notices_every_gradle_library_is_allowed_and_its_pom_name_known() {
    for lib in GRADLE_LIBRARIES {
        assert!(
            crate::bundle::notices::checked_licence(lib.coordinate, Some(lib.licence)).is_ok(),
            "{} {}",
            lib.coordinate,
            lib.licence
        );
        assert!(
            POM_LICENCES.iter().any(|(_, id)| *id == lib.licence),
            "{}: no POM name maps to {}",
            lib.coordinate,
            lib.licence
        );
        assert!(lib.coordinate.split(':').count() == 2, "{}", lib.coordinate);
    }
    for (name, id) in POM_LICENCES {
        assert!(
            crate::bundle::notices::checked_licence(name, Some(id)).is_ok(),
            "{id}"
        );
    }
    assert_eq!(
        pom_licence(&["The Apache Software License, Version 2.0".to_owned()]),
        Some(vec!["Apache-2.0"])
    );
    assert_eq!(
        pom_licence(&["GNU General Public License".to_owned()]),
        None
    );
}

/// Writes a POM for `coordinate` `version` into a Gradle cache below `home`.
fn cache_pom(home: &Path, coordinate: &str, version: &str, body: &str) {
    let (g, a) = coordinate.split_once(':').unwrap();
    let dir = home
        .join(r"caches\modules-2\files-2.1")
        .join(g)
        .join(a)
        .join(version)
        .join("0123abcd");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join(format!("{a}-{version}.pom")),
        format!("<project>{body}</project>"),
    )
    .unwrap();
}

#[test]
fn android_notices_read_a_poms_licences_or_its_parents() {
    let home = tmp("poms");
    cache_pom(
        &home,
        "org.example:own",
        "1.0",
        "<licenses><license><name>Apache 2.0</name><url>u</url></license></licenses>",
    );
    cache_pom(
        &home,
        "org.example:child",
        "2.0",
        "<parent><groupId>org.example</groupId><artifactId>parent</artifactId>\
         <version>7</version></parent><name>Not a licence</name>",
    );
    cache_pom(
        &home,
        "org.example:parent",
        "7",
        "<licenses>\n  <license>\n    <name> The Apache License, Version 2.0 </name>\n  \
         </license>\n</licenses>",
    );
    let lib = |c: &'static str, v: &'static str| GradleLibrary {
        coordinate: c,
        version: v,
        licence: "Apache-2.0",
    };
    assert_eq!(
        declared_licences(&home, &lib("org.example:own", "1.0")).unwrap(),
        ["Apache 2.0"]
    );
    assert_eq!(
        declared_licences(&home, &lib("org.example:child", "2.0")).unwrap(),
        ["The Apache License, Version 2.0"]
    );
    // A library Gradle never resolved here, or a parent missing: an error, never no licence.
    assert!(declared_licences(&home, &lib("org.example:absent", "1.0")).is_err());
    cache_pom(
        &home,
        "org.example:orphan",
        "1.0",
        "<parent><groupId>org.example</groupId><artifactId>gone</artifactId>\
         <version>1</version></parent>",
    );
    assert!(declared_licences(&home, &lib("org.example:orphan", "1.0")).is_err());
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn android_notices_read_licence_files_inside_jars_and_aars() {
    let classes = zip(&[
        ("a/B.class", b"code"),
        ("META-INF/androidx/x/LICENSE.txt", APACHE_WORDS.as_bytes()),
    ]);
    let aar = zip(&[
        ("AndroidManifest.xml", b"<manifest/>"),
        ("classes.jar", &classes),
        ("META-INF/NOTICE", b"Invented notice\r\n"),
        ("META-INF/empty-LICENSE", b"  "),
        ("META-INF/", b""),
    ]);
    let files = archive_licence_files(&aar).unwrap();
    let names: Vec<&str> = files.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(
        names,
        [
            "META-INF/NOTICE",
            "classes.jar!META-INF/androidx/x/LICENSE.txt"
        ]
    );
    assert_eq!(files[0].1, "Invented notice");
    // Jackson's way of naming the notices of code it carries.
    let jar = zip(&[
        ("META-INF/FastParser-NOTICE", b"Invented MIT notice"),
        ("META-INF/bigint-LICENSE", b"Invented BSD licence"),
        ("com/x/Y.class", b"code"),
    ]);
    assert_eq!(archive_licence_files(&jar).unwrap().len(), 2);
    assert!(archive_licence_files(b"not a zip").is_err());
}

#[test]
fn android_notices_give_a_librarys_own_files_and_the_standard_text_only_when_missing() {
    let lib = GradleLibrary {
        coordinate: "androidx.example:thing",
        version: "1.2.3",
        licence: "Apache-2.0",
    };
    let own = gradle_entry(
        &lib,
        vec![("META-INF/LICENSE.txt".into(), APACHE_WORDS.into())],
        true,
    )
    .unwrap();
    assert_eq!(own.texts, [APACHE_WORDS]);
    assert!(
        own.line
            .starts_with("androidx.example:thing 1.2.3 | Apache-2.0 | ")
    );
    assert!(own.line.contains("maven.google.com"), "{}", own.line);
    assert!(!own.notes.iter().any(|n| n.contains("standard text")));
    let bare = gradle_entry(
        &lib,
        vec![("META-INF/NOTICE".into(), "Invented.".into())],
        true,
    )
    .unwrap();
    assert_eq!(bare.texts.len(), 2);
    assert_eq!(bare.texts[0], "Invented.");
    assert!(bare.texts[1].contains("Apache License"));
    assert!(
        bare.notes
            .iter()
            .any(|n| n.contains("standard text of Apache-2.0"))
    );
    let bom = gradle_entry(&lib, Vec::new(), false).unwrap();
    assert!(bom.notes.iter().any(|n| n.contains("no code")));
    let central = GradleLibrary {
        coordinate: "org.example:thing",
        ..lib
    };
    assert_eq!(
        library_url(&central),
        "https://repo1.maven.org/maven2/org/example/thing/1.2.3/"
    );
    // A licence outside the allow-list stops the build.
    let gpl = GradleLibrary {
        licence: "GPL-3.0-only",
        ..lib
    };
    assert!(gradle_entry(&gpl, Vec::new(), true).is_err());
}

#[test]
fn android_notices_quote_libcxx_and_libcxxabi_from_the_ndks_notice() {
    let rule = "=".repeat(78);
    let component =
        |body: &str| format!("{rule}\n{LLVM_COMPONENT}\n{rule}\n\nApache words.\n\n{body}\n");
    let notice = [
        component("Clang's own part."),
        component("The libc++ library is dual licensed under invented terms.\n\nInvented MIT."),
        component("The libc++abi library is dual licensed under invented terms."),
        component("libunwind's part."),
    ]
    .concat();
    let texts = libcxx_texts(&notice.replace('\n', "\r\n")).unwrap();
    assert_eq!(texts.len(), 2);
    assert!(texts[0].starts_with(&rule), "{}", texts[0]);
    assert!(texts[0].contains("libc++ library") && texts[0].ends_with("Invented MIT."));
    assert!(!texts[0].contains("libc++abi") && !texts[0].contains("Clang's own"));
    assert!(texts[1].contains("libc++abi library") && !texts[1].contains("libunwind"));
    // Gone or said twice: the build stops.
    assert!(libcxx_texts(&component("Clang only.")).is_err());
    let twice = format!(
        "{notice}{}",
        component("The libc++ library is dual licensed again.")
    );
    assert!(libcxx_texts(&twice).is_err());
}

/// The scan of what the APK carries: every library under `lib/` is named by an entry of the
/// notices, so a library added to the APK cannot ship without one.
#[test]
fn android_notices_name_every_library_the_apk_carries() {
    let root = crate::repo_root();
    let mut named: Vec<String> = ANDROID_NATIVES
        .vendored
        .iter()
        .map(|v| v.what.to_owned())
        .chain(
            ANDROID_NATIVES
                .disclaimers
                .iter()
                .map(|d| d.what.to_owned()),
        )
        .collect();
    named.extend(
        prebuilt_entries(&root, Vec::new())
            .unwrap()
            .into_iter()
            .map(|e| e.line),
    );
    named.push(SECTION_CRATES.to_owned());
    let named = named.join("\n");
    let mut libraries: Vec<&str> = super::super::carried_names();
    libraries.push(
        super::super::LIBRARY_ENTRY
            .strip_prefix(super::super::LIB_DIR)
            .unwrap(),
    );
    assert_eq!(APP_LIBRARY, libraries[libraries.len() - 1]);
    for lib in libraries {
        let word = format!("{lib} ");
        let comma = format!("{lib},");
        let end = named.lines().any(|l| l.ends_with(lib));
        assert!(
            named.contains(&word) || named.contains(&comma) || end,
            "{lib} is in the APK but no notices entry names it (android::notices)"
        );
    }
    // The prebuilt entries point at ONNX Runtime's own files the APK carries.
    let ort = prebuilt_entries(&root, Vec::new()).unwrap().remove(0);
    for (_, entry) in super::super::NOTICES {
        assert!(ort.notes.iter().any(|n| n.contains(entry)), "{entry}");
    }
}

#[test]
fn android_notices_file_is_in_the_apks_licence_folder_where_the_app_reads_it() {
    assert!(NOTICES_ENTRY.starts_with(super::super::NOTICES_DIR));
    assert!(super::super::expected_entries().contains(&NOTICES_ENTRY.to_owned()));
    assert!(NOTICES_ENTRY.ends_with(crate::bundle::notices::NOTICES_FILE));
    // The phone reads it through Android's asset manager, by its path below `assets/`.
    let lib = std::fs::read_to_string(
        crate::repo_root().join("crates/earshot-device-android/src/lib.rs"),
    )
    .unwrap();
    let asset = lib
        .lines()
        .find_map(|l| l.trim().strip_prefix("pub const NOTICES_ASSET: &str = \""))
        .and_then(|rest| rest.strip_suffix("\";"))
        .expect("earshot-device-android declares NOTICES_ASSET on one line");
    assert_eq!(format!("assets/{asset}"), NOTICES_ENTRY);
}

#[test]
fn android_notices_tree_is_the_apps_crate_with_its_default_features_offline() {
    let args = tree_args();
    let at = |flag: &str| args[args.iter().position(|a| a == flag).unwrap() + 1].clone();
    assert_eq!(at("-p"), "earshot-android");
    assert_eq!(at("-e"), "normal,no-proc-macro");
    assert_eq!(at("--target"), "aarch64-linux-android");
    assert!(!args.contains(&"--features".to_owned()));
    assert!(args.contains(&"--locked".to_owned()));
    assert!(args.contains(&"--offline".to_owned()));
    // The desktop's still name its features.
    let desktop = crate::bundle::notices::tree_args("x86_64-pc-windows-msvc", &[]);
    assert!(desktop.contains(&"--features".to_owned()));
}

/// The real tree of the APK: every crate, npm package and Android library allowed and given a
/// text, the same text twice, no path of this machine, every crate and package named. Needs the
/// APK's crates in a cargo home, `pnpm install`, and Gradle's cache from an APK build; the NDK's
/// notice is stood in for.
#[test]
#[ignore = "needs an APK build's crates and Gradle cache: cargo test -p xtask \
            android_notices_the_real -- --ignored"]
fn android_notices_the_real_apk_tree_passes_and_is_named_whole() {
    let root = crate::repo_root();
    let dir = tmp("real");
    let rule = "=".repeat(78);
    let notice = LIBCXX_COMPONENTS
        .iter()
        .map(|w| format!("{rule}\n{LLVM_COMPONENT}\n{rule}\n\n{w} (invented).\n"))
        .collect::<String>();
    std::fs::write(dir.join("NOTICE"), notice).unwrap();
    let home = gradle_user_home();
    let (text, copyleft) = notices(&root, &dir.join("NOTICE"), &home).unwrap();
    let (again, _) = notices(&root, &dir.join("NOTICE"), &home).unwrap();
    assert_eq!(text, again, "the notices are deterministic");
    let homes = crate::bundle::notices::cargo_homes();
    let tree = crate::bundle::notices::tree_crates(&root, PACKAGE, &tree_args(), &homes).unwrap();
    let mut names: Vec<(String, String)> = tree.into_iter().map(|c| (c.name, c.version)).collect();
    assert!(names.len() > 100, "{}", names.len());
    let npm = crate::bundle::notices::npm_packages_of(&root, NPM_ROOTS).unwrap();
    assert!(npm.iter().any(|p| p.name == "react"));
    assert!(npm.iter().any(|p| p.name == "@fluentui/react-components"));
    assert!(!npm.iter().any(|p| p.name.starts_with("@earshot/")));
    names.extend(npm.into_iter().map(|p| (p.name, p.version)));
    names.extend(
        GRADLE_LIBRARIES
            .iter()
            .map(|l| (l.coordinate.to_owned(), l.version.to_owned())),
    );
    assert_eq!(
        crate::bundle::notices::missing_names(&text, &names),
        Vec::<String>::new()
    );
    for lib in super::super::carried_names() {
        assert!(text.contains(lib), "{lib}");
    }
    for want in [
        "whisper.cpp/LICENSE",
        "llama.cpp/LICENSE",
        "// Copyright 2024 Mozilla Foundation",
        "The author disclaims copyright",
        "Rust standard library ",
        "Gradle project :tauri-android",
        "MIT License",
    ] {
        assert!(text.contains(want), "{want}");
    }
    // Jackson's notices for the code it carries are quoted as it ships them.
    assert!(text.contains("FastDoubleParser"));
    // No path of this machine.
    let profile = std::env::var("USERPROFILE").unwrap_or_default();
    assert!(profile.is_empty() || !text.contains(&profile));
    assert!(!text.contains(&root.display().to_string()));
    // The install scan's rule, as `write` applies it.
    refuse_build_paths(
        &text,
        &crate::bundle::paths::Needles::of_this_user().unwrap(),
    )
    .unwrap();
    println!("{} bytes; file-level copyleft: {copyleft:?}", text.len());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn android_notices_refuse_a_gnu_file_inside_a_gradle_library_and_list_mpl_as_copyleft() {
    let lib = GradleLibrary {
        coordinate: "org.example:thing",
        version: "1.0",
        licence: "Apache-2.0",
    };
    let gpl = "GNU GENERAL PUBLIC LICENSE\nVersion 3, 29 June 2007 (invented copy)";
    let lgpl = "GNU LESSER GENERAL PUBLIC LICENSE (invented copy)";
    for (name, text) in [("META-INF/LICENSE", gpl), ("META-INF/x-NOTICE", lgpl)] {
        let err = gradle_entry(
            &lib,
            vec![
                ("META-INF/LICENSE.txt".into(), APACHE_WORDS.into()),
                (name.into(), text.into()),
            ],
            true,
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains(name), "{err:#}");
        // One sentence, no run of spaces from a lost line continuation.
        assert!(!format!("{err:#}").contains("  "), "{err:#}");
    }
    // The MPL-2.0 text names the GNU licences as secondary ones: let through, and listed.
    let mpl = GradleLibrary {
        licence: "MPL-2.0",
        ..lib
    };
    let text = crate::bundle::notices::canonical("MPL-2.0").unwrap();
    assert!(crate::bundle::notices::identify("LICENSE", text).contains(&"GPL"));
    let e = gradle_entry(&mpl, vec![("META-INF/LICENSE".into(), text.into())], true).unwrap();
    assert_eq!(e.copyleft, ["MPL-2.0"]);
    assert!(
        e.notes
            .iter()
            .any(|n| n.contains("Used unmodified under MPL-2.0"))
    );
    let plain = gradle_entry(&lib, vec![("LICENSE".into(), APACHE_WORDS.into())], true).unwrap();
    assert!(plain.copyleft.is_empty());
}

#[test]
fn android_notices_gnu_detection_is_not_fooled_by_the_mpl_text_or_short_headers() {
    let mpl = crate::bundle::notices::canonical("MPL-2.0").unwrap();
    // The MPL-2.0 text alone, even re-wrapped with other line endings and case: let through.
    assert!(!gnu_licence("LICENSE", mpl));
    assert!(!gnu_licence("LICENSE", &mpl.replace('\n', "\r\n  ")));
    // A GNU text beside the MPL words, or beside the whole MPL text: refused.
    let gpl = "GNU GENERAL PUBLIC LICENSE\nVersion 3 (invented copy)";
    assert!(gnu_licence(
        "NOTICE",
        &format!("{gpl}\nSee also the Mozilla Public License.")
    ));
    assert!(gnu_licence("LICENSE", &format!("{mpl}\n\n{gpl}")));
    // Short headers of every GNU licence.
    for header in [
        "Licensed under the GNU General Public License v2.",
        "This library is under the GNU Lesser General Public License.",
        "This library is under the GNU Library General Public License, version 2.",
        "Released under the GNU Affero General Public License v3.",
    ] {
        assert!(gnu_licence("x-NOTICE", header), "{header}");
    }
    assert!(!gnu_licence("LICENSE", APACHE_WORDS));
}

#[test]
fn android_notices_name_every_native_crate_missing_from_the_tree() {
    let p = |name: &str| Package {
        name: name.into(),
        version: "1.0.0".into(),
        licence: Some("MIT".into()),
        dir: PathBuf::new(),
        url: String::new(),
    };
    let all: Vec<Package> = [
        "whisper-rs-sys",
        "llama-cpp-sys-2",
        "ring",
        "libsqlite3-sys",
    ]
    .into_iter()
    .map(p)
    .collect();
    assert_eq!(natives_missing(&all), Vec::<String>::new());
    assert_eq!(
        natives_missing(&all[..2]),
        ["libsqlite3-sys".to_owned(), "ring".to_owned()]
    );
    assert_eq!(natives_missing(&[]).len(), 4);
}

#[test]
fn android_notices_refuse_a_build_machines_path_but_allow_earshots_copyright_line() {
    let needles =
        crate::bundle::paths::Needles::new("buildperson", r"C:\Users\Build Person").unwrap();
    let clean = format!("# Notices\n\n{}\n", crate::bundle::notices::OWN_COPYRIGHT);
    assert!(refuse_build_paths(&clean, &needles).is_ok());
    let leaked = format!("{clean}from {}\n", r"C:\Users\Build Person\.cargo\registry");
    assert!(refuse_build_paths(&leaked, &needles).is_err());
    assert!(refuse_build_paths("by buildperson\n", &needles).is_err());
}

#[test]
fn android_notices_wait_out_only_a_cold_gradle_cache() {
    let home = tmp("cold");
    let lib = GradleLibrary {
        coordinate: "org.example:absent",
        version: "1.0",
        licence: "Apache-2.0",
    };
    assert!(is_cold_gradle_cache(
        &cached_artefact(&home, &lib).unwrap_err()
    ));
    assert!(is_cold_gradle_cache(
        &declared_licences(&home, &lib).unwrap_err()
    ));
    // Any other failure stops the build.
    let bad = GradleLibrary {
        coordinate: "no-colon",
        ..lib
    };
    assert!(!is_cold_gradle_cache(
        &cached_artefact(&home, &bad).unwrap_err()
    ));
    let gpl = GradleLibrary {
        licence: "GPL-3.0-only",
        ..lib
    };
    assert!(!is_cold_gradle_cache(
        &gradle_entry(&gpl, Vec::new(), true).unwrap_err()
    ));
    let _ = std::fs::remove_dir_all(&home);
}
