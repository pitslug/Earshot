//! The APK's third-party notices (T10.6d): [`NOTICES_ENTRY`] in the APK, written by `cargo
//! xtask android build` from facts, the way [`crate::bundle::notices`] writes the installer's
//! and with its rules (the same licence allow-list, standard texts and entry format):
//!
//! - **Rust crates**: `earshot-android`'s normal dependency graph for `aarch64-linux-android`
//!   with its default features, as Gradle's Rust task builds it ([`tree_args`]), each crate's
//!   licence files from its registry source.
//! - **The Rust standard library**.
//! - **Native libraries**: the code those crates compile from sources they carry
//!   ([`ANDROID_NATIVES`]: whisper.cpp, llama.cpp, SQLite and the in-file notices the installer
//!   quotes too), and the libraries the APK carries prebuilt, listed by hand: ONNX Runtime (its
//!   own licence and notices are [`super::NOTICES`] beside this file) and the NDK's C++ runtime
//!   (its notice read from the NDK the build used, [`libcxx_texts`]). Every library the APK
//!   carries must be named ([`super::carried_names`], checked by a test).
//! - **JavaScript packages**: the production closure of the phone's UI ([`NPM_ROOTS`]).
//! - **Android libraries**: the Gradle runtime classpath of the release APK, listed by hand
//!   ([`GRADLE_LIBRARIES`], [`GRADLE_PROJECTS`]) and checked against what Gradle resolves after
//!   each build ([`gradle_problems`]), each library's licence read from its POM in Gradle's
//!   cache ([`pom_licence_names`]).
//! - **Earshot's own `LICENSE`**, first.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};

use crate::bundle::notices::{
    self, Disclaimer, Entry, IN_FILE, Natives, Package, Section, Vendored,
};

/// The notices' entry in the APK, beside ONNX Runtime's own ([`super::NOTICES_DIR`]).
pub const NOTICES_ENTRY: &str = "assets/licences/third-party-notices.txt";

/// The package whose crates the APK's notices list.
pub const PACKAGE: &str = "earshot-android";

/// The folders whose production dependencies make the phone's window (`vite build` of
/// `apps/android`, which imports `packages/ui` through the workspace).
pub const NPM_ROOTS: &[&str] = &["apps/android"];

/// The app's Rust library as the notices name it.
pub const APP_LIBRARY: &str = "libearshot_android_lib.so";

/// The licence files inside a crate's sources that cover code compiled into the APK.
pub const ANDROID_VENDORED: &[Vendored] = &[
    Vendored {
        krate: "whisper-rs-sys",
        what: "whisper.cpp and the ggml it carries, compiled into libearshot_android_lib.so",
        file: "whisper.cpp/LICENSE",
    },
    Vendored {
        krate: "llama-cpp-sys-2",
        what: "llama.cpp and the ggml it carries, built as libllama.so, libggml.so, \
               libggml-base.so and libggml-cpu.so in the APK",
        file: "llama.cpp/LICENSE",
    },
    Vendored {
        krate: "ring",
        what: "code ring took from the once_cell project",
        file: "src/polyfill/once_cell/LICENSE-MIT",
    },
    Vendored {
        krate: "ring",
        what: "code ring took from the once_cell project",
        file: "src/polyfill/once_cell/LICENSE-APACHE",
    },
    Vendored {
        krate: "ring",
        what: "code ring took from the fiat-crypto project",
        file: "third_party/fiat/LICENSE",
    },
];

/// SQLite, bundled by `rusqlite`'s `bundled` feature.
pub const ANDROID_DISCLAIMERS: &[Disclaimer] = &[Disclaimer {
    krate: "libsqlite3-sys",
    what: "SQLite, compiled into libearshot_android_lib.so",
    file: "sqlite3/sqlite3.c",
    phrase: "The author disclaims copyright to this source code",
}];

/// The APK's native code carried by its crates. The in-file notices are the installer's
/// ([`IN_FILE`]): the same llama.cpp and whisper.cpp sources are compiled on Android (the CPU
/// backend; the Vulkan folders the installer's scan also covers are not built here).
pub const ANDROID_NATIVES: Natives = Natives {
    vendored: ANDROID_VENDORED,
    in_file: IN_FILE,
    disclaimers: ANDROID_DISCLAIMERS,
    linked_prebuilt: &[],
};

/// The NDK's notice of its LLVM toolchain, below the NDK: it holds the licence of the C++
/// runtime the APK carries ([`super::LIBCXX`], from the same `prebuilt` folder).
pub const LIBCXX_NOTICE: &str = r"toolchains\llvm\prebuilt\windows-x86_64\NOTICE";

/// The heading line that starts each LLVM component's licence in [`LIBCXX_NOTICE`].
const LLVM_COMPONENT: &str =
    "The LLVM Project is under the Apache License v2.0 with LLVM Exceptions:";

/// The words that mark the components of [`LIBCXX_NOTICE`] built into `libc++_shared.so`:
/// libc++ and the libc++abi it holds.
pub const LIBCXX_COMPONENTS: [&str; 2] = [
    "The libc++ library is dual licensed",
    "The libc++abi library is dual licensed",
];

/// A library of the APK's Gradle runtime classpath: its Maven coordinate, the version Gradle
/// resolves and the licence its POM declares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GradleLibrary {
    /// `group:artifact`.
    pub coordinate: &'static str,
    /// The version resolved.
    pub version: &'static str,
    /// Its licence (SPDX), as its POM declares it ([`POM_LICENCES`]).
    pub licence: &'static str,
}

/// Every library of the release APK's runtime classpath (`universalReleaseRuntimeClasspath`), as
/// Gradle resolved it on 2026-11-30 (T10.8vb added WorkManager): the app's own dependencies (`app/build.gradle.kts`) and
/// Tauri's Android library's, with everything they bring. A change to any of them fails the build
/// until this list says so ([`gradle_problems`]).
pub const GRADLE_LIBRARIES: &[GradleLibrary] = &[
    GradleLibrary {
        coordinate: "androidx.activity:activity",
        version: "1.10.1",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.activity:activity-ktx",
        version: "1.10.1",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.annotation:annotation",
        version: "1.9.1",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.annotation:annotation-experimental",
        version: "1.4.1",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.annotation:annotation-jvm",
        version: "1.9.1",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.appcompat:appcompat",
        version: "1.7.1",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.appcompat:appcompat-resources",
        version: "1.7.1",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.arch.core:core-common",
        version: "2.2.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.arch.core:core-runtime",
        version: "2.2.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.cardview:cardview",
        version: "1.0.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.collection:collection",
        version: "1.4.2",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.collection:collection-jvm",
        version: "1.4.2",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.concurrent:concurrent-futures",
        version: "1.1.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.concurrent:concurrent-futures-ktx",
        version: "1.1.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.constraintlayout:constraintlayout",
        version: "2.0.1",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.constraintlayout:constraintlayout-solver",
        version: "2.0.1",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.coordinatorlayout:coordinatorlayout",
        version: "1.1.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.core:core",
        version: "1.13.1",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.core:core-ktx",
        version: "1.13.1",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.core:core-viewtree",
        version: "1.0.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.cursoradapter:cursoradapter",
        version: "1.0.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.customview:customview",
        version: "1.1.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.documentfile:documentfile",
        version: "1.0.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.drawerlayout:drawerlayout",
        version: "1.1.1",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.dynamicanimation:dynamicanimation",
        version: "1.0.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.emoji2:emoji2",
        version: "1.3.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.emoji2:emoji2-views-helper",
        version: "1.3.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.fragment:fragment",
        version: "1.5.4",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.interpolator:interpolator",
        version: "1.0.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.legacy:legacy-support-core-utils",
        version: "1.0.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.lifecycle:lifecycle-common",
        version: "2.10.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.lifecycle:lifecycle-common-jvm",
        version: "2.10.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.lifecycle:lifecycle-livedata",
        version: "2.10.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.lifecycle:lifecycle-livedata-core",
        version: "2.10.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.lifecycle:lifecycle-livedata-core-ktx",
        version: "2.10.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.lifecycle:lifecycle-process",
        version: "2.10.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.lifecycle:lifecycle-runtime",
        version: "2.10.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.lifecycle:lifecycle-runtime-android",
        version: "2.10.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.lifecycle:lifecycle-runtime-ktx",
        version: "2.10.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.lifecycle:lifecycle-runtime-ktx-android",
        version: "2.10.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.lifecycle:lifecycle-service",
        version: "2.10.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.lifecycle:lifecycle-viewmodel",
        version: "2.10.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.lifecycle:lifecycle-viewmodel-android",
        version: "2.10.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.lifecycle:lifecycle-viewmodel-ktx",
        version: "2.10.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.lifecycle:lifecycle-viewmodel-savedstate",
        version: "2.10.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.lifecycle:lifecycle-viewmodel-savedstate-android",
        version: "2.10.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.loader:loader",
        version: "1.0.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.localbroadcastmanager:localbroadcastmanager",
        version: "1.0.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.print:print",
        version: "1.0.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.profileinstaller:profileinstaller",
        version: "1.4.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.recyclerview:recyclerview",
        version: "1.1.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.resourceinspection:resourceinspection-annotation",
        version: "1.0.1",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.room:room-common",
        version: "2.7.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.room:room-common-jvm",
        version: "2.7.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.room:room-runtime",
        version: "2.7.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.room:room-runtime-android",
        version: "2.7.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.savedstate:savedstate",
        version: "1.4.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.savedstate:savedstate-android",
        version: "1.4.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.savedstate:savedstate-ktx",
        version: "1.4.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.sqlite:sqlite",
        version: "2.5.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.sqlite:sqlite-android",
        version: "2.5.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.sqlite:sqlite-framework",
        version: "2.5.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.sqlite:sqlite-framework-android",
        version: "2.5.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.startup:startup-runtime",
        version: "1.1.1",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.tracing:tracing",
        version: "1.2.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.tracing:tracing-ktx",
        version: "1.2.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.transition:transition",
        version: "1.5.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.vectordrawable:vectordrawable",
        version: "1.1.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.vectordrawable:vectordrawable-animated",
        version: "1.1.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.versionedparcelable:versionedparcelable",
        version: "1.1.1",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.viewpager2:viewpager2",
        version: "1.0.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.viewpager:viewpager",
        version: "1.0.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.webkit:webkit",
        version: "1.14.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "androidx.work:work-runtime",
        version: "2.12.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "com.fasterxml.jackson.core:jackson-annotations",
        version: "2.15.3",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "com.fasterxml.jackson.core:jackson-core",
        version: "2.15.3",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "com.fasterxml.jackson.core:jackson-databind",
        version: "2.15.3",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "com.fasterxml.jackson.datatype:jackson-datatype-json-org",
        version: "2.15.3",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "com.fasterxml.jackson:jackson-bom",
        version: "2.15.3",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "com.google.android.material:material",
        version: "1.12.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "com.google.errorprone:error_prone_annotations",
        version: "2.15.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "com.google.guava:listenablefuture",
        version: "1.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "org.jetbrains.kotlin:kotlin-bom",
        version: "1.8.22",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "org.jetbrains.kotlin:kotlin-stdlib",
        version: "2.2.10",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "org.jetbrains.kotlinx:kotlinx-coroutines-android",
        version: "1.9.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "org.jetbrains.kotlinx:kotlinx-coroutines-bom",
        version: "1.9.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "org.jetbrains.kotlinx:kotlinx-coroutines-core",
        version: "1.9.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "org.jetbrains.kotlinx:kotlinx-coroutines-core-jvm",
        version: "1.9.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "org.jetbrains.kotlinx:kotlinx-serialization-bom",
        version: "1.7.3",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "org.jetbrains.kotlinx:kotlinx-serialization-core",
        version: "1.7.3",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "org.jetbrains.kotlinx:kotlinx-serialization-core-jvm",
        version: "1.7.3",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "org.jetbrains:annotations",
        version: "23.0.0",
        licence: "Apache-2.0",
    },
    GradleLibrary {
        coordinate: "org.jspecify:jspecify",
        version: "1.0.0",
        licence: "Apache-2.0",
    },
];

/// Gradle projects of the classpath built from a crate's sources, by crate: Tauri's Android
/// library comes from the `tauri` crate (`mobile/android`), whose licence the crate's entry
/// gives.
pub const GRADLE_PROJECTS: &[(&str, &str)] = &[(":tauri-android", "tauri")];

/// The Gradle configuration whose libraries the release APK holds.
pub const GRADLE_CONFIGURATION: &str = "universalReleaseRuntimeClasspath";

/// How a POM names a licence, and the SPDX id it stands for: the names the classpath's POMs use
/// (read 2026-11-29). An unknown name fails the build.
pub const POM_LICENCES: &[(&str, &str)] = &[
    ("The Apache Software License, Version 2.0", "Apache-2.0"),
    ("The Apache License, Version 2.0", "Apache-2.0"),
    ("Apache License, Version 2.0", "Apache-2.0"),
    ("Apache 2.0", "Apache-2.0"),
];

/// The quote Gradle 8 puts around a project's path in its listing.
const QUOTE: char = '\'';

/// Deadline of Gradle's dependency listing.
const GRADLE_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// The sections' headings, in order.
pub const SECTION_CRATES: &str = "Rust crates compiled into libearshot_android_lib.so";
/// See [`SECTION_CRATES`].
pub const SECTION_STD: &str = "The Rust standard library";
/// See [`SECTION_CRATES`].
pub const SECTION_NATIVE: &str = "Native libraries";
/// See [`SECTION_CRATES`].
pub const SECTION_NPM: &str = "JavaScript packages in the app's window";
/// See [`SECTION_CRATES`].
pub const SECTION_GRADLE: &str = "Android libraries";

/// `cargo tree`'s arguments for the APK's crates: `earshot-android` with its default features
/// (the Tauri CLI passes none) on `aarch64-linux-android`.
#[must_use]
pub fn tree_args() -> Vec<String> {
    notices::tree_args_of(PACKAGE, crate::build::ANDROID_ARM64, "")
}

/// The texts of [`LIBCXX_COMPONENTS`] in `notice` ([`LIBCXX_NOTICE`]'s text): each LLVM component
/// runs from its heading (and the rule line above it) to the next component's, and each of the
/// words must be in exactly one component.
///
/// # Errors
/// A component missing or found twice.
pub fn libcxx_texts(notice: &str) -> Result<Vec<String>> {
    let notice = notices::normalise(notice);
    let lines: Vec<&str> = notice.lines().collect();
    let starts: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, l)| l.trim() == LLVM_COMPONENT)
        .map(|(i, _)| i.saturating_sub(1))
        .collect();
    let components: Vec<String> = starts
        .iter()
        .enumerate()
        .map(|(k, &s)| {
            let end = starts.get(k + 1).copied().unwrap_or(lines.len());
            lines[s..end].join("\n").trim().to_owned()
        })
        .collect();
    LIBCXX_COMPONENTS
        .iter()
        .map(|words| {
            let found: Vec<&String> = components.iter().filter(|c| c.contains(words)).collect();
            match found.as_slice() {
                [one] => Ok((*one).clone()),
                [] => bail!(
                    "the NDK's {LIBCXX_NOTICE} has no LLVM component saying \"{words}\": find \
                     the C++ runtime's licence (android::notices::LIBCXX_COMPONENTS)"
                ),
                _ => bail!("the NDK's {LIBCXX_NOTICE} says \"{words}\" in more than one component"),
            }
        })
        .collect()
}

/// The entries of the libraries the APK carries prebuilt: ONNX Runtime (from
/// [`super::BUILD_MANIFEST`]) and the NDK's C++ runtime, whose licence texts are `libcxx`
/// ([`libcxx_texts`]).
///
/// # Errors
/// An unreadable manifest, ONNX Runtime missing from it or under a licence not allowed.
pub fn prebuilt_entries(root: &Path, libcxx: Vec<String>) -> Result<Vec<Entry>> {
    let m = crate::manifest::Manifest::load(&root.join(super::BUILD_MANIFEST))?;
    let ort = m
        .artefacts
        .iter()
        .find(|a| a.id == super::ORT_ARTEFACT)
        .with_context(|| format!("no {} in {}", super::ORT_ARTEFACT, super::BUILD_MANIFEST))?;
    notices::checked_licence(&ort.attribution, Some(&ort.licence))?;
    let beside: Vec<&str> = super::NOTICES.iter().map(|(_, e)| *e).collect();
    let (expr, _) = notices::checked_licence(
        "the NDK's C++ runtime",
        Some("Apache-2.0 WITH LLVM-exception"),
    )?;
    Ok(vec![
        Entry {
            line: format!("libonnxruntime.so | {} | {}", ort.licence, ort.attribution),
            texts: Vec::new(),
            notes: vec![
                "Taken unchanged from Microsoft's onnxruntime-android package on Maven Central."
                    .to_owned(),
                format!(
                    "Its licence and third-party notices are {} in the APK.",
                    beside.join(" and ")
                ),
            ],
            copyleft: Vec::new(),
        },
        Entry {
            line: format!(
                "{} | {expr} | LLVM's libc++ and libc++abi, from the Android NDK, \
                 https://github.com/llvm/llvm-project",
                super::LIBCXX
            ),
            texts: libcxx,
            notes: vec![
                "Copied unchanged from the Android NDK; its licence is quoted from the NDK's \
                 notice of its LLVM toolchain."
                    .to_owned(),
            ],
            copyleft: Vec::new(),
        },
    ])
}

/// Groups published on Google's Maven repository rather than Maven Central.
const GOOGLE_MAVEN_GROUPS: &[&str] = &["androidx.", "com.google.android."];

/// Where `lib` is published.
#[must_use]
pub fn library_url(lib: &GradleLibrary) -> String {
    let (group, artifact) = lib
        .coordinate
        .split_once(':')
        .unwrap_or((lib.coordinate, ""));
    if GOOGLE_MAVEN_GROUPS.iter().any(|g| group.starts_with(g)) {
        format!(
            "https://maven.google.com/web/index.html#{group}:{artifact}:{}",
            lib.version
        )
    } else {
        format!(
            "https://repo1.maven.org/maven2/{}/{artifact}/{}/",
            group.replace('.', "/"),
            lib.version
        )
    }
}

/// The licence and notice files inside a library's jar or aar (`bytes`; an aar's `classes.jar`
/// read too), by name, sorted: any entry whose file name holds `LICENSE`, `LICENCE`, `NOTICE` or
/// `COPYING`, without case (Jackson ships `FastDoubleParser-NOTICE` and `bigint-LICENSE` beside
/// its own). Read lossily, as crates' files are.
///
/// # Errors
/// An archive that cannot be read.
pub fn archive_licence_files(bytes: &[u8]) -> Result<Vec<(String, String)>> {
    const MAX: u64 = 64 << 20;
    let is_licence = |name: &str| {
        let base = name.rsplit('/').next().unwrap_or(name).to_uppercase();
        !name.ends_with('/')
            && ["LICENSE", "LICENCE", "NOTICE", "COPYING"]
                .iter()
                .any(|w| base.contains(w))
    };
    let mut found = Vec::new();
    let read = |bytes: &[u8], prefix: &str, found: &mut Vec<(String, String)>| -> Result<()> {
        let mut r = std::io::Cursor::new(bytes);
        for (name, _) in crate::archive::zip_entries(&mut r)? {
            if is_licence(&name) {
                let text = crate::archive::read_zip_entry(&mut r, &name, MAX)?;
                let text = notices::normalise(&String::from_utf8_lossy(&text));
                if !text.trim().is_empty() {
                    found.push((format!("{prefix}{name}"), text));
                }
            }
        }
        Ok(())
    };
    read(bytes, "", &mut found)?;
    let mut r = std::io::Cursor::new(bytes);
    let has_classes = crate::archive::zip_entries(&mut r)?
        .iter()
        .any(|(n, _)| n == "classes.jar");
    if has_classes {
        let inner = crate::archive::read_zip_entry(&mut r, "classes.jar", MAX)?;
        read(&inner, "classes.jar!", &mut found)?;
    }
    found.sort();
    Ok(found)
}

/// The jar or aar of `lib` in Gradle's cache below `home` (the one file of its version folders
/// that is not a sources or javadoc jar), or `None` when it has none (a bill of materials, only
/// a POM).
///
/// # Errors
/// No version folder (Gradle has not resolved it here), or more than one artefact.
pub fn cached_artefact(home: &Path, lib: &GradleLibrary) -> Result<Option<PathBuf>> {
    let mut found: Vec<PathBuf> = Vec::new();
    for dir in cached_dirs(home, lib.coordinate, lib.version)? {
        for e in std::fs::read_dir(&dir).with_context(|| format!("read {}", dir.display()))? {
            let path = e?.path();
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            let code = name.ends_with(".aar")
                || (name.ends_with(".jar")
                    && !name.ends_with("-sources.jar")
                    && !name.ends_with("-javadoc.jar"));
            if code {
                found.push(path);
            }
        }
    }
    found.sort();
    match found.as_slice() {
        [] => Ok(None),
        [one] => Ok(Some(one.clone())),
        _ => bail!(
            "{} {} has more than one artefact in Gradle's cache: {found:?}",
            lib.coordinate,
            lib.version
        ),
    }
}

/// A library Gradle has not resolved on this machine yet: the one failure the notices may wait
/// out before the APK's first Gradle run ([`is_cold_gradle_cache`]).
#[derive(Debug)]
pub struct NotInGradleCache(String);

impl std::fmt::Display for NotInGradleCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for NotInGradleCache {}

/// Whether `e` failed only because a library is not in Gradle's cache yet.
#[must_use]
pub fn is_cold_gradle_cache(e: &anyhow::Error) -> bool {
    e.chain().any(|c| c.is::<NotInGradleCache>())
}

/// The folders of `coordinate` `version` in Gradle's cache below `home` (one per file hash).
fn cached_dirs(home: &Path, coordinate: &str, version: &str) -> Result<Vec<PathBuf>> {
    let (group, artifact) = coordinate
        .split_once(':')
        .with_context(|| format!("{coordinate} is not group:artifact"))?;
    let dir = home
        .join(r"caches\modules-2\files-2.1")
        .join(group)
        .join(artifact)
        .join(version);
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(anyhow::Error::new(NotInGradleCache(format!(
                "{coordinate} {version} is not in Gradle's cache ({}): build the APK first",
                dir.display()
            ))));
        }
        Err(e) => return Err(e).with_context(|| format!("read {}", dir.display())),
    };
    let mut dirs: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    Ok(dirs)
}

/// Whether a licence or notice file names a GNU licence (GPL, LGPL, AGPL) after any copy of the
/// MPL-2.0 text in it is taken out: that text names the GNU licences as secondary ones, so it
/// alone is let through, never a file that holds a GNU text beside it. Compared with letter case
/// and white space folded.
#[must_use]
pub fn gnu_licence(name: &str, text: &str) -> bool {
    let fold = |t: &str| {
        t.to_lowercase()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    };
    let mut rest = fold(text);
    if let Some(mpl) = notices::canonical("MPL-2.0") {
        rest = rest.replace(&fold(mpl), " ");
    }
    notices::identify(name, &rest)
        .iter()
        .any(|id| matches!(*id, "GPL" | "LGPL" | "AGPL"))
}

/// The entry of `lib`: its licence (checked against the allow-lists), its licence and notice
/// files `files` ([`archive_licence_files`]), and the standard text of its licence when none of
/// them holds it.
///
/// # Errors
/// A licence not allowed or with no standard text.
pub fn gradle_entry(
    lib: &GradleLibrary,
    files: Vec<(String, String)>,
    code: bool,
) -> Result<Entry> {
    let who = format!("{} {}", lib.coordinate, lib.version);
    let (expr, chosen) = notices::checked_licence(&who, Some(lib.licence))?;
    // A file carried inside the library under a GNU licence stops the build, whatever its POM
    // says ([`gnu_licence`]).
    for (name, text) in &files {
        ensure!(
            !gnu_licence(name, text),
            "{who} carries {name}, which is under a GNU licence: nothing copyleft may ship \
             (AGENTS.md ground rule 11); ask the owner"
        );
    }
    let mut notes = vec!["Its licence is the one its POM declares.".to_owned()];
    if !code {
        notes.push("A list of versions for Gradle; it puts no code in the APK.".to_owned());
    }
    let held = |id: &str| {
        files
            .iter()
            .any(|(n, t)| notices::identify(n, t).contains(&id))
    };
    let missing: Vec<_> = chosen.iter().filter(|t| !held(&t.id)).cloned().collect();
    let mut texts: Vec<String> = files.into_iter().map(|(_, t)| t).collect();
    if !missing.is_empty() {
        texts.extend(notices::standard_texts(&who, &missing)?);
        notes.extend(notices::standard_text_notes("library", &missing));
    }
    let copyleft: Vec<String> = chosen
        .iter()
        .filter(|t| notices::FILE_COPYLEFT_ACCEPTED.contains(&t.id.as_str()))
        .map(|t| t.id.clone())
        .collect();
    for id in &copyleft {
        notes.push(format!(
            "Used unmodified under {id}; its source code is at {}.",
            library_url(lib)
        ));
    }
    Ok(Entry {
        line: format!(
            "{} {expr} | {}",
            notices::package_line_start(lib.coordinate, lib.version),
            library_url(lib)
        ),
        texts,
        notes,
        copyleft,
    })
}

/// The entries of the APK's Android libraries: [`GRADLE_LIBRARIES`] with their files from
/// Gradle's cache below `home`, then [`GRADLE_PROJECTS`] from the crates of `packages`.
///
/// # Errors
/// As [`gradle_entry`] and [`cached_artefact`]; a project's crate not in the tree.
pub fn gradle_entries(home: &Path, packages: &[Package]) -> Result<Vec<Entry>> {
    let mut entries = Vec::new();
    for lib in GRADLE_LIBRARIES {
        let artefact = cached_artefact(home, lib)?;
        let files = match &artefact {
            Some(path) => archive_licence_files(
                &std::fs::read(path).with_context(|| format!("read {}", path.display()))?,
            )
            .with_context(|| format!("read {}", path.display()))?,
            None => Vec::new(),
        };
        entries.push(gradle_entry(lib, files, artefact.is_some())?);
    }
    for (project, krate) in GRADLE_PROJECTS {
        let p = packages
            .iter()
            .find(|p| p.name == *krate)
            .with_context(|| {
                format!("Gradle project {project} comes from {krate}, which is not in the tree")
            })?;
        entries.push(Entry {
            line: format!(
                "Gradle project {project}, from the sources of {} {} | {} | {}",
                p.name,
                p.version,
                p.licence.as_deref().unwrap_or(""),
                p.url
            ),
            texts: Vec::new(),
            notes: vec![format!(
                "Its licence is that crate's, given with its entry under \"{SECTION_CRATES}\"."
            )],
            copyleft: Vec::new(),
        });
    }
    Ok(entries)
}

/// The crates [`ANDROID_NATIVES`] names that are not among `packages`: each would be skipped
/// silently, so the notices refuse to be written while any is.
#[must_use]
pub fn natives_missing(packages: &[Package]) -> Vec<String> {
    let mut names: Vec<&str> = ANDROID_NATIVES
        .vendored
        .iter()
        .map(|v| v.krate)
        .chain(ANDROID_NATIVES.in_file.iter().map(|n| n.krate))
        .chain(ANDROID_NATIVES.disclaimers.iter().map(|d| d.krate))
        .chain(ANDROID_NATIVES.linked_prebuilt.iter().map(|l| l.krate))
        .collect();
    names.sort_unstable();
    names.dedup();
    names
        .into_iter()
        .filter(|n| !packages.iter().any(|p| p.name == *n))
        .map(str::to_owned)
        .collect()
}

/// The APK's notices, with `libcxx_notice` the NDK's [`LIBCXX_NOTICE`] and `gradle_home`
/// Gradle's user folder ([`gradle_user_home`]), and the packages under file-level copyleft (by
/// `name version`), for the owner.
///
/// # Errors
/// As [`crate::bundle::notices::notices`] and [`gradle_entries`]; an unreadable NDK notice.
pub fn notices(
    root: &Path,
    libcxx_notice: &Path,
    gradle_home: &Path,
) -> Result<(String, Vec<String>)> {
    let homes = notices::cargo_homes();
    let tree = notices::tree_crates(root, PACKAGE, &tree_args(), &homes)?;
    let packages = notices::crate_packages(&tree, &homes)?;
    let mut copyleft = Vec::new();
    let crates = notices::entries_of(&packages, &mut copyleft)?;
    let npm = notices::entries_of(&notices::npm_packages_of(root, NPM_ROOTS)?, &mut copyleft)?;
    let missing = natives_missing(&packages);
    ensure!(
        missing.is_empty(),
        "android::notices::ANDROID_NATIVES names crates no longer in the APK's tree: {}",
        missing.join(", ")
    );
    let mut native = notices::vendored_entries_of(&packages, &ANDROID_NATIVES, "arm64")?;
    let gradle = gradle_entries(gradle_home, &packages)?;
    for e in &gradle {
        if !e.copyleft.is_empty() {
            copyleft.push(format!("{} ({})", e.line, e.copyleft.join(", ")));
        }
    }
    native.extend(prebuilt_entries(
        root,
        libcxx_texts(&notices::read_text(libcxx_notice)?)?,
    )?);
    let sections = vec![
        Section {
            heading: SECTION_CRATES.to_owned(),
            intro: "The app's library. Each crate's licence files as it publishes them; where it \
                    publishes none, the standard text of its licence. Where a crate offers a \
                    choice of licences, its entry says which one Earshot uses and gives only \
                    that one's text."
                .to_owned(),
            entries: crates,
        },
        Section {
            heading: SECTION_STD.to_owned(),
            intro: "Rust's standard library, compiled into the app's library with every Rust \
                    program."
                .to_owned(),
            entries: vec![notices::rust_std_entry(root)?],
        },
        Section {
            heading: SECTION_NATIVE.to_owned(),
            intro: "Libraries compiled from the sources a crate above carries, with the licence \
                    files those sources hold and the notices inside their source files, and the \
                    libraries the APK carries as their makers publish them."
                .to_owned(),
            entries: native,
        },
        Section {
            heading: SECTION_NPM.to_owned(),
            intro: "The packages the window's page is built from, each with its licence files \
                    as it publishes them; where it publishes none, the standard text of its \
                    licence."
                .to_owned(),
            entries: npm,
        },
        Section {
            heading: SECTION_GRADLE.to_owned(),
            intro: "The Java and Kotlin libraries the APK's code is built with.".to_owned(),
            entries: gradle,
        },
    ];
    let own = notices::own_licence(
        &std::fs::read_to_string(root.join("LICENSE")).context("read LICENSE")?,
    );
    let version = crate::bundle::workspace_version(root)?;
    Ok((
        notices::render(
            &format!("# Third-party notices: Earshot {version} for Android (arm64-v8a)"),
            &own,
            &sections,
        ),
        copyleft,
    ))
}

/// Refuses notices `text` that name the build machine (its user or home folder), by the
/// install scan's rule (`bundle::paths::scan_bytes`, which allows only `OWN_COPYRIGHT`).
///
/// # Errors
/// A finding, described.
pub fn refuse_build_paths(text: &str, needles: &crate::bundle::paths::Needles) -> Result<()> {
    let found =
        crate::bundle::paths::scan_bytes(Path::new(NOTICES_ENTRY), text.as_bytes(), needles);
    match found {
        None => Ok(()),
        Some(f) => bail!(
            "the APK's third-party notices name the build machine: {}",
            crate::bundle::paths::describe(&[f])
        ),
    }
}

/// Writes [`notices`] into `dir` as [`notices::NOTICES_FILE`], prints the packages under
/// file-level copyleft, and returns it as a carried file at [`NOTICES_ENTRY`].
///
/// # Errors
/// As [`notices`]; a failed write.
pub fn write(root: &Path, ndk: &Path, dir: &Path) -> Result<super::Carried> {
    let (text, copyleft) = notices(root, &ndk.join(LIBCXX_NOTICE), &gradle_user_home())?;
    refuse_build_paths(&text, &crate::bundle::paths::Needles::of_this_user()?)?;
    for p in &copyleft {
        println!(
            "xtask android: {}: under file-level copyleft, used unmodified: {p}",
            notices::NOTICES_FILE
        );
    }
    std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    let source = dir.join(notices::NOTICES_FILE);
    std::fs::write(&source, &text).with_context(|| format!("write {}", source.display()))?;
    Ok(super::Carried {
        entry: NOTICES_ENTRY.to_owned(),
        source,
        sha256: crate::bench_meeting::sha256_hex(text.as_bytes()),
    })
}

/// A resolved classpath: its libraries (`group:artifact`, version) and its Gradle projects.
pub type Classpath = (BTreeSet<(String, String)>, BTreeSet<String>);

/// What Gradle's `dependencies` task prints for one configuration, as the resolved libraries
/// (`group:artifact`, version) and the projects: a version after `->` is the one resolved;
/// constraints (`(c)`) and unresolved entries (`(n)`) are not on the classpath.
///
/// # Errors
/// No dependency line at all (Gradle printed something else).
pub fn parse_gradle_dependencies(stdout: &str) -> Result<Classpath> {
    let mut libraries = BTreeSet::new();
    let mut projects = BTreeSet::new();
    let mut any = false;
    for line in stdout.lines() {
        let Some(at) = line.find("--- ") else {
            continue;
        };
        if !line[..at].ends_with(['+', '\\']) {
            continue;
        }
        any = true;
        let item = line[at + 4..].trim();
        if item.ends_with("(c)") || item.ends_with("(n)") {
            continue;
        }
        let item = item.trim_end_matches("(*)").trim();
        if let Some(project) = item.strip_prefix("project ") {
            // Gradle 8 quotes the path (`project ':tauri-android'`).
            projects.insert(project.trim().trim_matches(QUOTE).to_owned());
            continue;
        }
        let (declared, resolved) = match item.split_once(" -> ") {
            Some((d, r)) => (d.trim(), Some(r.trim())),
            None => (item, None),
        };
        let parts: Vec<&str> = declared.split(':').collect();
        let (coordinate, version) = match (parts.as_slice(), resolved) {
            ([g, a, _], Some(r)) | ([g, a], Some(r)) => (format!("{g}:{a}"), r.to_owned()),
            ([g, a, v], None) => (format!("{g}:{a}"), (*v).to_owned()),
            _ => bail!("a Gradle dependency line of another shape: {line}"),
        };
        libraries.insert((coordinate, version));
    }
    ensure!(any, "Gradle listed no dependency of {GRADLE_CONFIGURATION}");
    Ok((libraries, projects))
}

/// What differs between the classpath Gradle resolved and [`GRADLE_LIBRARIES`] /
/// [`GRADLE_PROJECTS`]: each library or project on one side only. Empty when they agree.
#[must_use]
pub fn gradle_problems(
    libraries: &BTreeSet<(String, String)>,
    projects: &BTreeSet<String>,
) -> Vec<String> {
    let listed: BTreeSet<(String, String)> = GRADLE_LIBRARIES
        .iter()
        .map(|l| (l.coordinate.to_owned(), l.version.to_owned()))
        .collect();
    let listed_projects: BTreeSet<String> = GRADLE_PROJECTS
        .iter()
        .map(|(p, _)| (*p).to_owned())
        .collect();
    let mut out: Vec<String> = libraries
        .difference(&listed)
        .map(|(c, v)| {
            format!(
                "{c} {v} is on the APK's classpath but not in android::notices::GRADLE_LIBRARIES"
            )
        })
        .collect();
    out.extend(listed.difference(libraries).map(|(c, v)| {
        format!("{c} {v} is in android::notices::GRADLE_LIBRARIES but not on the APK's classpath")
    }));
    out.extend(projects.difference(&listed_projects).map(|p| {
        format!(
            "Gradle project {p} is on the classpath but not in android::notices::GRADLE_PROJECTS"
        )
    }));
    out.extend(listed_projects.difference(projects).map(|p| {
        format!(
            "Gradle project {p} is in android::notices::GRADLE_PROJECTS but not on the classpath"
        )
    }));
    out
}

/// The licence names of a POM's `<licenses>`, in order.
#[must_use]
pub fn pom_licence_names(pom: &str) -> Vec<String> {
    let Some(start) = pom.find("<licenses>") else {
        return Vec::new();
    };
    let Some(len) = pom[start..].find("</licenses>") else {
        return Vec::new();
    };
    let block = &pom[start..start + len];
    block
        .split("<name>")
        .skip(1)
        .filter_map(|s| s.split_once("</name>").map(|(n, _)| n.trim().to_owned()))
        .collect()
}

/// The SPDX ids of a POM's licence `names` ([`POM_LICENCES`]); `None` for a name not known.
#[must_use]
pub fn pom_licence(names: &[String]) -> Option<Vec<&'static str>> {
    names
        .iter()
        .map(|n| {
            POM_LICENCES
                .iter()
                .find(|(k, _)| *k == n)
                .map(|(_, id)| *id)
        })
        .collect()
}

/// Gradle's user folder: `GRADLE_USER_HOME`, else `.gradle` in the user's profile.
#[must_use]
pub fn gradle_user_home() -> PathBuf {
    std::env::var_os("GRADLE_USER_HOME").map_or_else(
        || PathBuf::from(std::env::var_os("USERPROFILE").unwrap_or_default()).join(".gradle"),
        PathBuf::from,
    )
}

/// The text of the POM of `coordinate` `version` in Gradle's cache below `home`.
///
/// # Errors
/// No cached POM.
fn cached_pom(home: &Path, coordinate: &str, version: &str) -> Result<String> {
    let artifact = coordinate.split_once(':').map_or(coordinate, |(_, a)| a);
    let name = format!("{artifact}-{version}.pom");
    let path = cached_dirs(home, coordinate, version)?
        .into_iter()
        .map(|d| d.join(&name))
        .find(|p| p.is_file())
        .with_context(|| format!("no {name} in Gradle's cache"))?;
    notices::read_text(&path)
}

/// The text of the first element `tag` inside `xml`, trimmed.
fn element<'a>(xml: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let start = xml.find(&open)? + open.len();
    let len = xml[start..].find(&format!("</{tag}>"))?;
    Some(xml[start..start + len].trim())
}

/// The licence names `lib`'s POM declares, read from its parent POMs (up to four) when it
/// declares none itself (Guava's `listenablefuture` takes its licence from `guava-parent`).
///
/// # Errors
/// A POM, or a parent it names, not in Gradle's cache below `home`.
pub fn declared_licences(home: &Path, lib: &GradleLibrary) -> Result<Vec<String>> {
    let mut pom = cached_pom(home, lib.coordinate, lib.version)?;
    for _ in 0..4 {
        let names = pom_licence_names(&pom);
        if !names.is_empty() {
            return Ok(names);
        }
        let Some(parent) = element(&pom, "parent") else {
            return Ok(Vec::new());
        };
        let (Some(g), Some(a), Some(v)) = (
            element(parent, "groupId"),
            element(parent, "artifactId"),
            element(parent, "version"),
        ) else {
            return Ok(Vec::new());
        };
        pom = cached_pom(home, &format!("{g}:{a}"), v)?;
    }
    Ok(Vec::new())
}

/// Runs Gradle's `dependencies` task of [`GRADLE_CONFIGURATION`] in the APK's Gradle project
/// (offline: the build just resolved it) and checks it against [`GRADLE_LIBRARIES`] and
/// [`GRADLE_PROJECTS`], and each library's licence against its cached POM.
///
/// # Errors
/// Gradle failing or cut off, or any difference.
pub fn check_gradle(root: &Path) -> Result<usize> {
    let project = super::gradle_main_dir(root)
        .ancestors()
        .nth(3)
        .context("the Gradle project's folder")?
        .to_path_buf();
    let mut cmd = std::process::Command::new(project.join("gradlew.bat"));
    cmd.args([
        "--offline",
        "-q",
        ":app:dependencies",
        "--configuration",
        GRADLE_CONFIGURATION,
    ])
    .current_dir(&project);
    let what = format!("gradlew :app:dependencies --configuration {GRADLE_CONFIGURATION}");
    let out = crate::proc::run_with_timeout(&mut cmd, GRADLE_TIMEOUT)
        .with_context(|| format!("{what} could not start or took too long"))?;
    out.require_complete(&what)?;
    ensure!(out.success, "{what} failed: {}", out.describe());
    let (libraries, projects) = parse_gradle_dependencies(&out.stdout)?;
    let mut problems = gradle_problems(&libraries, &projects);
    let home = gradle_user_home();
    for lib in GRADLE_LIBRARIES {
        match declared_licences(&home, lib) {
            Err(e) => problems.push(format!("{} {}: {e:#}", lib.coordinate, lib.version)),
            Ok(names) => match pom_licence(&names) {
                Some(ids) if ids == [lib.licence] => {}
                _ => problems.push(format!(
                    "{} {}'s POM declares {names:?}, not {} (android::notices::POM_LICENCES)",
                    lib.coordinate, lib.version, lib.licence
                )),
            },
        }
    }
    if !problems.is_empty() {
        bail!("the APK's Android libraries:\n{}", problems.join("\n"));
    }
    Ok(libraries.len() + projects.len())
}

#[cfg(test)]
mod tests;
