# Android build (T10.1)

What it takes to build Earshot's portable crates for Android, and what the Android app (T10.2 on) has to carry. Measured on the Windows x64 desktop on 2026-11-28 with NDK 30.0.16248370, cargo-ndk 4.1.2, CMake 4.4.4 and Ninja 1.13.2, and run on a Pixel (Android API 37, `arm64-v8a`).

## The command

```powershell
cargo xtask build --target aarch64-linux-android
```

It builds `earshot-core`, `earshot-asr-whisper` (whisper-rs 0.16.0, whisper.cpp 1.8.3), `earshot-onnx` (ort 2.0.0-rc.15, `load-dynamic`) and, since T10.4d, `earshot-llm-local` (llama-cpp-sys-2 0.1.160, `dynamic-link`) in release for `aarch64-linux-android`, into `<target-dir>\aarch64-linux-android\release`: `--target-dir` if given, else `CARGO_TARGET_DIR` when set (Android only), else `C:\eb`. It never builds the whole workspace, which holds Windows-only crates (WASAPI capture, the desktop app), and takes no features (CPU only). `cargo xtask build --app` refuses the Android target.

Prerequisites are GATE-05's: the Android SDK and NDK (`ANDROID_NDK_HOME`, or the newest `<ANDROID_HOME>\ndk\<version>`), cargo-ndk, Ninja and CMake on PATH, and the Rust target `aarch64-linux-android`. `cargo xtask doctor` checks them.

## How it is wired (xtask/src/build.rs)

- **cargo-ndk** runs cargo (`cargo ndk -t arm64-v8a -P 26 build ...`): it is the linker and sets the NDK's compilers for cc-built crates. It passes `--target` itself.
- **whisper.cpp's CMake** uses CMake's own Android support, not the NDK's toolchain file. The `cmake` crate sets `CMAKE_SYSTEM_NAME=Android` and `CMAKE_SYSTEM_PROCESSOR=aarch64` for the target. xtask adds `CMAKE_ANDROID_NDK`, `CMAKE_SYSTEM_VERSION=26`, `CMAKE_GENERATOR=Ninja` and `CMAKE_MAKE_PROGRAM` (Ninja by full path). whisper-rs-sys forwards every `CMAKE_*` variable. The NDK's `android.toolchain.cmake` would need `ANDROID_ABI`, which whisper-rs-sys does not forward, and it falls back to `armeabi-v7a` without it.
- **Paths for CMake use forward slashes.** A backslash in `CMAKE_ANDROID_NDK` is written into CMake's generated `CMakeSystem.cmake` as an escape, and the configure fails with a syntax error.
- **`CMAKE_C_FLAGS` / `CMAKE_CXX_FLAGS` are set to `-fPIC -g0`** (`build::ANDROID_C_FLAGS`), so the `cmake` crate adds no flags of its own. The `-g0` is for llama.cpp (below): the NDK's toolchain file puts `-g` in front of these flags, the APK carries llama.cpp's libraries as built (their bytes are pinned, so nothing strips them), and their debug records named the NDK's folder, which sits under the build user's home (T10.6f); the later `-g0` wins. Otherwise it passes whisper-rs-sys's `/utf-8`, which whisper-rs-sys adds whenever its build script runs on Windows (`cfg!(target_os = "windows")` is the host's cfg in a build script), and clang reads it as an input file.
- **Release flags:** `.cargo/config.toml`'s MSVC `CMAKE_*_FLAGS_RELEASE` apply to every target, so xtask overrides them with `-O3 -DNDEBUG` (`native_flags::release_flags_env`). `check_optimised` reads the built CMake cache afterwards.
- **bindgen** gets `--sysroot=<ndk sysroot> -isystem <ndk clang>/include` through `BINDGEN_EXTRA_CLANG_ARGS_aarch64_linux_android`. Without it the host libclang finds no `stdbool.h`, and whisper-rs-sys falls back to its bundled bindings with only a warning.
- **llama.cpp (T10.4d)** is built by llama-cpp-sys-2, which does not use CMake's own Android support: it sets `CMAKE_TOOLCHAIN_FILE` to the NDK's `android.toolchain.cmake` with `ANDROID_ABI` and `ANDROID_PLATFORM` itself, after it forwards the `CMAKE_*` variables, so its toolchain file wins. It finds the NDK from `ANDROID_NDK` and the API level from `ANDROID_API_LEVEL` (its own default is 28), which xtask sets to the same NDK and to 26, and it points bindgen at the NDK sysroot itself. Ninja, the `-fPIC -g0` flags, the release-flag override and `GGML_CPU_ARM_ARCH` reach it through the same forwarded variables. It never configures again once a build exists, so after a change to any of them run `cargo clean --release --target aarch64-linux-android -p llama-cpp-sys-2` (with the build's target folder) before the next build; the APK's path scan prints that remedy when it finds something in a llama.cpp library.
- **llama.cpp's C++ runtime** is `libc++_shared.so`, the one whisper-rs-sys links: `earshot-llm-local` turns on llama-cpp-sys-2's `shared-stdcxx` feature for Android only. Without it the NDK toolchain file links `c++_static` (llama-cpp-sys-2's comment says otherwise), and each of llama.cpp's libraries carries its own static libc++.
- **llama.cpp's libraries:** with `dynamic-link` its ggml is a set of shared libraries (`libllama.so`, `libggml.so`, `libggml-base.so`, `libggml-cpu.so` in llama-cpp-sys-2's `<out_dir>/lib`), apart from whisper.cpp's static ggml. That separation holds only while no binary that holds both exports whisper's `ggml_*` or `gguf_*` symbols, and while `-lggml` resolves to llama.cpp's `libggml.so`. The app's library is the first binary holding both (T10.4f): `cargo xtask android build` checks with `llvm-nm -D --defined-only` that it exports no `ggml_*` or `gguf_*` symbol. That `-lggml` resolves to llama.cpp's library matters once the app calls llama.cpp (T10.4), and is not yet checked.
- **Which llama.cpp build is this run's:** cargo-ndk 4.1.2 reads cargo's JSON messages itself and passes on only compiler messages, and a shared target folder keeps older `llama-cpp-sys-2-<hash>` folders from other package sets. So `llama-cpp-sys-2` is also a root of the build (`-p llama-cpp-sys-2`), and cargo keeps `libllama_cpp_sys_2.d` beside the profile. It writes the file only when its contents would change or it is missing, so its time proves nothing, but what it names is always the last build's. `llama_dlls::android_libs` takes this run's `out` folder from the `out/bindings.rs` it names (read with Make's escapes), checks the `.so` set in `<out_dir>/lib`, and the build prints it. A broken set is refused with the exact `cargo clean ... -p llama-cpp-sys-2` for the build's target folder. The rule relies on cargo 1.99's build-folder layout, `build\<pkg>-<hash>\out`; later cargo writes `build\<pkg>\<hash>\out`, so after a toolchain bump check the layout and update `out_dir_from_dep_info` (its error says so). The copies llama-cpp-sys-2 links into the profile folder itself are not checked and may be stale: it links them only when its build script runs and only where no file of that name exists, and `cargo clean -p` leaves them. `cargo xtask android build` copies them into the APK from `<out_dir>/lib` (T10.4f), and no model is fetched for the phone.
- **Target folder:** without `--target-dir`, an Android build uses `CARGO_TARGET_DIR` when it is set, so lanes can keep their own `C:\eb\<name>`; otherwise the short-folder rule of the other targets. The 30-byte profile-root limit guards only MSBuild's file tracker under ggml's nested Vulkan build, and the Android build uses Ninja and builds no Vulkan.
- **`advapi32`:** whisper-rs-sys 0.15.0 also asks for `-ladvapi32` under the host's cfg, so linking anything Android that holds whisper.cpp fails in lld. `crates/earshot-asr-whisper/build.rs` puts an empty archive of that name on the link path for Android targets built on Windows. It adds no code. Remove it when whisper-rs-sys tests the target.

## Choices

- **Minimum API level 26** (Android 8.0), as `ANDROID_API`. That is above Tauri 2's default `minSdkVersion` 24. The native code builds and links there. T10.2's app manifest takes the same value or higher, never lower. T10.3's microphone foreground service type needs API 29 behaviour at run time, which the app checks then, not the native floor.
- **CPU baseline** `armv8.2-a+dotprod+i8mm` (`GGML_CPU_ARM_ARCH`, the ARM64 Windows value from `.cargo/config.toml`, which cargo applies to every target). The Pixel reports `asimddp` (dot product) and `i8mm` in `/proc/cpuinfo`, so it fits. A phone without int8 matrix multiply (Cortex-A78 and older cores) would fail on the first such instruction. v2 targets the Pixel, so this stays until another phone is in scope.
- **ABI:** `arm64-v8a` only.

## What ran on the Pixel

The library test binaries were linked for Android (`cargo ndk ... test --no-run --lib`), pushed to `/data/local/tmp` with `libc++_shared.so`, and run there:

| Crate | Passed | Failed | Why the failures |
|---|---|---|---|
| earshot-onnx | 63 | 0 | |
| earshot-asr-whisper | 48 | 1 | reads `models/manifest.toml` from the repo |
| earshot-core | 651 | 117 | every one reads a repo file (fixtures, snapshots, scenario files) not on the phone |

So whisper.cpp and the core run on the device. ONNX Runtime itself was not loaded: `load-dynamic` opens `libonnxruntime.so` only at run time, and no library was on the phone.

## What the app must carry (T10.2)

- **`libonnxruntime.so`** from Microsoft's official `com.microsoft.onnxruntime:onnxruntime-android` AAR on Maven Central (MIT). Version 1.31.0 is published and matches the desktop's pinned 1.31.0 and ort's `api-31`. Carried since T10.4f (below).
- **`libc++_shared.so`** from the NDK (`sysroot/usr/lib/aarch64-linux-android`). whisper-rs-sys links `c++_shared` on Android (and llama.cpp since T10.4d), so the app's `jniLibs/arm64-v8a` needs it beside the Rust library. Carried since T10.4f.
- **Models** come from the models folder as on Windows. Nothing here bundles them: the phone downloads them (T10.4g, "Models on the phone").

## Engines in the APK (T10.4f)

- **The runtime with its engines:** `earshot-android` depends on `earshot-runtime` with `engines` on Android only (a target-specific dependency), so whisper.cpp, ONNX Runtime's adapter and llama.cpp are compiled into the app's library; host builds and `cargo test -p earshot-android` stay without them. `cargo xtask build --target aarch64-linux-android` builds `earshot-runtime` (its default features are the engines) beside the T10.1 crates. Nothing calls the engines on the phone yet (T10.4).
- **ONNX Runtime:** artefact `onnxruntime-android` (set `android`) of xtask's own manifest `xtask/android-build.toml`, read only by `cargo xtask android build`, from `repo1.maven.org` (answered directly, no redirect, 2026-11-29). It is not in `models/manifest.toml`: that file is embedded in the app and its hosts become the app's download allowlist, so the app's parser and allowlist never see Maven Central (the `xtask/bundler-tools.toml` precedent; `download_manifest_allowlist_has_the_manifest_hosts` pins its absence). The AAR is downloaded into the models folder under paths no `models/manifest.toml` artefact uses. Only the AAR's `jni/arm64-v8a/libonnxruntime.so` is a pinned member and only it reaches the APK: the AAR's Java classes, its other ABIs and its manifest (which asks for `INTERNET` and registers a telemetry initialiser) are never used. Maven Central publishes SHA-1 and MD5 for the file, not SHA-256; the manifest records the SHA-1 as the publisher's checksum and pins its own SHA-256. The AAR's own manifest says `minSdkVersion` 24, below the app's 26.
- **Licence and notices:** the AAR holds no licence file (the POM names the MIT licence). The APK carries ONNX Runtime 1.31.0's `LICENSE` and `ThirdPartyNotices.txt` as `assets/licences/onnxruntime/LICENSE` and `assets/licences/onnxruntime/ThirdPartyNotices.txt`, taken from the pinned members of `onnxruntime-win-x64` in `models/manifest.toml` (Microsoft's v1.31.0 GitHub release zip, also in set `android` there, so `fetch-models --set android` fetches what the APK takes from that file). The same files at tag v1.31.0 on `raw.githubusercontent.com` were not usable: on 2026-11-29 `github.com/microsoft/onnxruntime` answered 404 (the repository page, its tag, its raw files and the release asset URL the manifest pins), so a machine without the zip in its models folder cannot fetch it at the moment.
- **Extracted at install:** a release APK at `minSdk` 26 would by default keep its native libraries inside the APK (`extractNativeLibs="false"`), and `nativeLibraryDir` would hold no `libonnxruntime.so` to hash. `app/build.gradle.kts` sets `packaging.jniLibs.useLegacyPackaging = true` (pinned by `earshot-android`'s `pins_gradle_extracts_native_libraries_at_install`), and `cargo xtask android build` fails unless Gradle's merged release manifest says `android:extractNativeLibs="true"`. Cost: the libraries are compressed in the APK and written out again at install. Measured on the 2026-11-29 build: the APK went from 108.7 MB (stored libraries) to 34.7 MB, and the installed app now holds the APK plus 107.1 MB of extracted libraries, about 141.8 MB in all against 108.7 MB before (about 33 MB more on the phone). On the Pixel, after `adb install`, `ls -l <pm path folder>/lib/arm64` listed all seven libraries, and `sha256sum` of `libonnxruntime.so` there gave the pinned `8005a741...`.
- **Loading it:** on Android `earshot_onnx::init` checks the file name (`libonnxruntime.so`) and the digest (`ORT_ANDROID_LIB_SHA256`), refusing any other name or digest before reading the file; it does not check the folder. `earshot_onnx::android_library(native_lib_dir)` names the file in the app's native library folder (`ApplicationInfo.nativeLibraryDir`), where the caller (T10.4) must take it from. `tests/runtime_pins.rs` ties the pin to the manifest. Telemetry is off as on Windows.
- **How the files get in:** `cargo xtask android build` builds through the Tauri CLI with the native environment of `cargo xtask build --target aarch64-linux-android` (`build::apply_android_native_env`, the non-MSVC release flags, `CARGO_TARGET_DIR` at that build's folder and the same neutral `CARGO_HOME`, so both share one build; `android::apk_build_env`), and passes `-- -p llama-cpp-sys-2` to cargo so its dep-info names the llama.cpp build the app was linked against. That dep-info and Gradle's merged release manifest are deleted before each APK build and must exist after it, because cargo and an up-to-date Gradle task leave a file untouched and its time proves nothing. The manifests' artefacts are fetched and verified once per `android build`. Before Gradle packs the APK, xtask requires `jniLibs`, `jniLibs/arm64-v8a`, `assets` and `assets/licences` under `gen/android/app/src/main` to be real folders (not links or junctions), removes every other ABI folder under `jniLibs`, removes anything else from `jniLibs/arm64-v8a` (the app's own library, which the Tauri CLI links there, stays), empties `assets/licences/`, and copies in ONNX Runtime and its notices (from the verified extractions, re-checked against their member pins), the NDK's `libc++_shared.so` and llama.cpp's `.so` set (all ignored by git). llama.cpp's set is known only after the Rust build inside Gradle, so the previous build's set goes in first; when the APK then holds other bytes (a first build, or llama.cpp rebuilt), the files are placed again and the APK built once more.
- **Checked in the built APK:** the entries under `lib/` and `assets/licences/` must be exactly `android::expected_entries()`: the app's library, `libonnxruntime.so`, `libllama.so`, `libggml.so`, `libggml-base.so`, `libggml-cpu.so` and `libc++_shared.so` in `lib/arm64-v8a/` only, and the two notices. Each carried file must have exactly the bytes of its source (read with `archive::read_zip_entry`). Every entry under `lib/` must be deflated (legacy packaging; a stored library would be mapped from the APK, not extracted). The merged manifest must extract native libraries, and hold exactly the permissions and components of `android::MANIFEST_ALLOWED` with no `tools:` attribute (T10.8vb: every element but the root, with the application's attributes; WorkManager's components less its foreground service and diagnostics receiver, which the app's manifest removes with `tools:node="remove"`). `llvm-nm -D --defined-only` must show no `ggml_*` or `gguf_*` export from the app's library or ONNX Runtime, and no export of any carried library (the app's included) that `libc++_shared.so` also exports (one libc++).
- **No build machine's paths (T10.6f):** every entry, decompressed, the entry names and the APK file's own bytes are scanned for the build user's name and home folder by `bundle-check`'s rule (`bundle::paths`: UTF-8 and UTF-16, any case, Earshot's own copyright line the one allowed sentence), and any finding fails the build, naming the entry and what it found. An APK that fails any check is moved to `<apk>.unverified`, so no unverified file is left where the APK is looked for. The Rust build inside Gradle gets the neutral `CARGO_HOME` of `cargo xtask build` (`C:\eb\cargo-home`, T9.1j): under the user's own one, panic locations of every registry crate named their home folder. It gets no `--remap-path-prefix` or `--sysroot`, because the Tauri CLI's cargo-mobile2 owns the target's rustflags, so the scan is the guard against any other embedded path. The scan covers the unsigned APK Gradle writes: signing adds the APK signing block and, with v1 signing, `META-INF/<ALIAS>.*` files, so the signed file is scanned again with `cargo xtask android scan` before it leaves the owner's devices (below, "Signing").

## Models on the phone (T10.4g)

The phone's models folder is the `models` folder of the app's data folder (Tauri's `app_data_dir`, Android's `dataDir`, `/data/data/io.github.pitslug.earshot/models`), laid out as `EARSHOT_MODELS` is on Windows. The one rule for it is `earshot_android_lib::models::models_dir`, which is `earshot_store::DataDir::models_dir` of the store's root (the store creates the folder at start). ONNX Runtime is not a model here: it comes in the APK.

- **What the phone needs:** Settings, Models shows the total still to download and lists the speech helpers of the Android build (manifest set `helpers-android`: Silero, segmentation and CAM++, never a Windows library) and the in-person ladder on the CPU (English): Parakeet 0.6B v2, Parakeet 110M and Whisper base.en (`earshot_runtime::phone_models::model_names`). Each shows its size and state, Download (Continue download when bytes are held), Stop while it downloads (the `.part` is kept) and Remove (never the speech helpers or Whisper base.en, never while it downloads or a meeting uses it).
- **How they arrive:** in-app download (the owner, 2026-11-29, PLAN D26), only when Download is pressed. The release APK holds `INTERNET` for this. At start, on a thread of its own, the app puts back any extraction a crash left aside (`host::recover_extractions`, as the desktop does); every models command waits for that. Each download runs on a thread of its own (`models::ModelJobs`), builds its own downloader for the manifest (`earshot-net` over `download::manifest_allowlist()`: the manifest's hosts on hop 0, its redirect hosts after) and goes through `Catalogue::download` with the desktop's `.part`, resume, size and SHA-256 rules, progress throttle and extraction (`android_models.rs`). Refusals are fixed copy in the phone's words (`phone_models::download_refusal`, `catalogue_refusal`).
- **What the tests prove about other connections:** `network_scan` in `earshot-android` is a scan of names. It fails if the phone's Rust names any network client, address lookup or runtime entry point known to connect (summary writer setup, sync setup, join and threads, updates) other than the manifest's downloader in `android_models.rs`; if the app's Kotlin or Java, in any source set, names a connection API; or if the page's content security policy changes at all. A runtime function that connects inside and is not on its list would pass it, so a phone meeting (T10.4) must use local-only summary writers, and T10.4 adds the compile-level seam. The web view itself never leaves the app's pages: `navigation::navigation_allowed` refuses every other navigation. Its limit: tauri-runtime-wry 2.12.3 (`src/lib.rs` lines 4821 to 4826) allows, without asking the hook, a URL the `url` crate cannot parse (`.unwrap_or(true)`), so the content security policy is the first line and the guard the second; re-read those lines on every Tauri upgrade. The guard allows the Vite server only at `localhost:1421`, so `tauri android dev --host` (the dev server at a LAN address) shows a blank page by design.

For development a model can still be pushed with `adb` and copied in with `run-as`, which works only on a debuggable build (`tauri android build --debug`, or `tauri android dev`), not on the release APK:

```powershell
adb push "$env:LOCALAPPDATA\Earshot\models\silero\silero_vad.onnx" /data/local/tmp/
```

```powershell
adb shell run-as io.github.pitslug.earshot mkdir -p models/silero
```

```powershell
adb shell run-as io.github.pitslug.earshot cp /data/local/tmp/silero_vad.onnx models/silero/
```

```powershell
adb shell rm /data/local/tmp/silero_vad.onnx
```

`/data/local/tmp` is readable by the app's `run-as` shell. Check with `adb shell run-as io.github.pitslug.earshot ls -l models/silero`.

## The app's APK (T10.2a)

```powershell
cargo xtask android build
```

It runs `tauri android build --apk --target aarch64` in `apps/android` (the `@earshot/android` front end and the `earshot-android` crate). That builds the front end, then the Rust library through the Gradle project's Rust task, then a release APK. Output: `apps\android\src-tauri\gen\android\app\build\outputs\apk\universal\release\app-universal-release-unsigned.apk`, about 11 MB, `io.github.pitslug.earshot`, `arm64-v8a` only, minimum API 26, target API 37 (PLAN D26).

- **Prerequisites:** GATE-05's, plus `JAVA_HOME` (Android Studio's `jbr`) and Windows **Developer Mode**. The Tauri CLI symlinks the built library into `jniLibs`, and without Developer Mode Windows refuses ("Creation symbolic link is not allowed").
- **The Gradle project is committed** (`apps/android/src-tauri/gen/android`, from `tauri android init`). Its wrapper is pinned by `distributionSha256Sum` (Gradle 9.6.1, checked by `android_gradle_wrapper_is_pinned_by_sha256`). The Android Gradle plugin, Kotlin and AndroidX versions are fixed in its build files. A first build downloads them from services.gradle.org, Google's Maven and Maven Central, for the build only.
- **Internet only for model downloads:** until T10.4g the release manifest held no `INTERNET` (only `src/debug/AndroidManifest.xml` did, for `tauri android dev`'s dev server). Since T10.4g it holds `INTERNET` for the in-app model downloads alone (above, "Models on the phone"), and `android_release_manifest_asks_for_internet_and_nothing_new` pins exactly the recording permissions plus `INTERNET`, and plain http off in release builds (`usesCleartextTraffic` false). The Android TV launcher entries were removed too.
- **reqwest:** Tauri depends on it on Android and calls it only under `cfg(all(dev, mobile))`, its dev-server proxy. The net guard allows it in `earshot-android`'s Android graph only as a direct dependency of `tauri` (`net_guard::ALLOWED_BENEATH`, D26). Tauri's `dev` cfg means "no `custom-protocol` feature", not the debug profile. So `earshot-android` turns `custom-protocol` on by default, and no build of it compiles the proxy unless default features are turned off for a dev build against the Vite server.
- **Unsigned:** installing on the phone needs a signing key. That and the app's version (the APK says `1.0` until `tauri.conf.json` gets one) are open.

### Signing (T10.6h)

Nothing in this repo signs the APK: `cargo xtask android build` writes the unsigned file above, and which key signs it, where that key lives and on which machine is the owner's, still open. Until the owner chooses otherwise the step is the SDK's own `apksigner` from the installed build-tools, run on the owner's machine against the owner's keystore, for example:

```powershell
apksigner sign --ks <keystore> --out <signed.apk> <unsigned.apk>
```

Signing adds bytes the build's scan never saw: the APK signing block (v2 and v3, between the last entry and the central directory) and, with v1 signing, `META-INF/<ALIAS>.SF` and `.RSA` (or `.DSA`, `.EC`). A certificate's subject and a key's alias can name a person, and they land in exactly those bytes. So scan the signed file with `cargo xtask android scan` before it leaves the owner's devices:

```powershell
cargo xtask android scan <signed.apk>
```

What it does, in order:

1. **Prints the signing certificates** (each signer's subject and issuer distinguished names) to the terminal, never to a file, so the person signing sees what the certificate says. They come from the SDK's own `apksigner verify --print-certs-pem` (the newest build-tools under `ANDROID_HOME`, with `JAVA_HOME`'s `bin` first on PATH); when that cannot run or the file does not verify (an unsigned APK), it says so and goes on. Printing judges nothing.
2. **Runs the build's scan** (`android::check_apk_paths`: every entry decompressed, the entry names and the file's own bytes) for the name and home folder of the account running `scan`, by `bundle::paths`' rule (UTF-8 and UTF-16, any case, Earshot's own copyright line the one allowed sentence).
3. **Checks the same three views against the private names list** that `cargo xtask public-guard` uses (`EARSHOT_PRIVATE_NAMES`, else `%USERPROFILE%\.earshot-private\names.txt`), by its rule (whole words, any case, UTF-8 and UTF-16), when that list is present. Findings name the list line and the place, never the list's text, and an entry whose own name holds a listed name is shown by a hash, as public-guard shows paths.

Its last line says whether the names list was present and checked or NOT present. It fails on any finding of step 2 or 3, and never moves the file.

What it detects: a name or home folder of the account running it, or any listed name, written as text in UTF-8 or UTF-16 anywhere in the file, inside an entry (decompressed), in an entry's name (a v1 key alias names `META-INF/<ALIAS>.SF`), or in bytes outside every entry (the v2 and v3 signing block, which holds the certificate in DER). A certificate subject is plain text in those bytes (UTF-8, PrintableString or BMPString), so a name there is found.

What it does not detect:

- **Another account's names:** step 2 knows only the account running `scan`. Run it under the account that built and signed the APK. A different build account's name is found only if it is on the names list.
- **Names not on the list:** without the list (the last line says NOT present), a person's real name in a certificate subject passes unless it is the running account's user name. Read the printed subject and issuer.
- **Text the rules do not read:** names split across fields, abbreviated, in another encoding (UTF-32, T61 text outside ASCII) or a whole-word list entry run into letters; and anything compressed inside an entry's own data (a nested archive), since only the APK's own entries are decompressed.

Nothing in a certificate is allowed: a name in a subject or alias fails like any other finding, and allowing exact certificate bytes is the owner's decision, not the scan's. A key whose certificate names nobody avoids the question.

## Linting the Android-only Rust (T10.4l)

```powershell
cargo xtask android clippy
```

The one supported way to lint the packages whose code a Windows host build never compiles. It runs `cargo ndk -t arm64-v8a -P 26 clippy` over `earshot-android`, `earshot-capture-android`, `earshot-device-android`, `earshot-hardware`, `earshot-store` and `earshot-vault-android` (`android::CLIPPY_PACKAGES`) with `--all-targets` and `-D warnings`. `android_clippy_packages_are_every_crate_with_android_only_code` pins that list to every workspace package whose sources name `target_os = "android"` anywhere outside a `cfg!(...)` expression or a `//` comment line, so an attribute on one line, split over several (rustfmt's shape) or sharing a line counts, and a mention that is not an attribute fails the pin rather than passing quietly.

It also lints every package with Rust under a non-Windows `cfg` that Android compiles (T10.6g, `android::NON_WINDOWS_PACKAGES`: earshot-capture-wasapi, earshot-cli, earshot-hardware, earshot-llm, earshot-llm-local, earshot-proc, earshot-runtime, earshot-store, earshot-sync-server, earshot-worker and xtask), because Android is a non-Windows target and the Windows host's clippy never compiles that code. `android_clippy_lints_every_crate_with_non_windows_code` pins that list, together with `android::NON_WINDOWS_NOT_LINTED`, to every package whose sources hold such a `cfg` outside a `cfg!(...)` expression or a `//` comment line: any `windows` word inside an unclosed `not(` (`not(windows)`, `not(any(windows, test))`, `not(target_os = "windows")`, `not(target_family = "windows")`, on one line or split over several), and `unix` or `target_family = "unix"` outside a `not(`. All the packages run in one cargo invocation, so their features unify: earshot-runtime is linted on Android with `engines` on, and its no-engines shape is linted only by linux-check and ci's `clippy-worker` step.

Code Android does not compile is pinned apart (`android::OFF_ANDROID_PACKAGES`, by the same test): `target_os = "linux"`, or a `not(...)` naming Windows together with Android or `unix`. A package whose only such code is of this kind can never be in the Android list. earshot-hardware's and earshot-store's (`not(any(windows, target_os = "android"))`) are linted by linux-check's clippy steps for those crates (earshot-store's step was added by T10.6g and is not verified until linux-check runs); earshot-worker's `not(any(unix, windows))` compiles on neither Linux nor Android, and nothing lints it.

Two gaps remain, both named in those lists: that earshot-worker code, and earshot-desktop, which uses Tauri's desktop-only APIs (tray, menus, the global shortcut and single-instance plugins), so it does not build for Android, and linux-check has no WebKitGTK to build it on Linux; its non-Windows code is mostly the refusals and no-ops of a Windows-only app.

- **No hand-set variables:** it gives cargo the native environment `cargo xtask build --target aarch64-linux-android` and `cargo xtask android build` use (`build::apply_android_native_env`: the NDK, Ninja, the CMake and bindgen settings above) and the non-MSVC C/C++ release flags, so whisper.cpp's and llama.cpp's build scripts run as they do there. `CLIPPY_CONF_DIR` is the repo root, as in ci's workspace clippy step.
- **Target folder:** the Android build's (`build::build_target_dir`: `CARGO_TARGET_DIR` when set, else the short folder), in the dev profile (`<target-dir>\aarch64-linux-android\debug` and `<target-dir>\debug` for build scripts). It never touches the release profile the APK is built in, so the next `cargo xtask android build` finds its build as it left it. The first run builds whisper.cpp and llama.cpp once for the dev profile.
- **Front end first:** `earshot-android` compiles `apps/android/dist` in, so a fresh checkout needs `cmd /c pnpm install --frozen-lockfile` and `cmd /c pnpm -r build` (the command says so when the folder is missing).
- **Verdict:** a failed exit fails with clippy's output; a clean exit counts only with its output read to the end and cargo's closing `Finished` line. Cargo runs with `CARGO_TERM_COLOR=never` and `CARGO_TERM_QUIET=false`, so a cargo config cannot colour or hide that line, and colour codes are stripped before it is read anyway.
- **Progress:** the output is captured and judged at the end, so the command (like `cargo xtask android build`) prints a "still running" line every 3 minutes, and on success prints any build-script warnings (`warning: <package>@<version>: ...`).

## Recording (T10.3)

- **Path of the audio:** `CaptureService` (a microphone foreground service in the app module, `gen/android/app/src/main/java/io/github/pitslug/earshot/`) reads 20 ms PCM16 mono chunks at 48 kHz from `AudioRecord` on its own thread and calls `nativeChunk`, a JNI method on the service class. The library is already loaded in the process, so the call lands in `earshot-capture-android`'s `android.rs`, which copies the chunk and queues it for `AndroidSource` (the core `AudioSource`). PCM never crosses Tauri's plugin bridge.
- **Session rules:** which session records and what each start or stop does is one pure Kotlin function, `CaptureLifecycle.transition` (state and command in, state and actions out, no Android types); `CaptureService` only applies its actions, so a JVM test can drive the rules (no test framework is added yet: its licence is the owner's question).
- **Start and stop:** the Kotlin `RecorderPlugin`, registered by `earshot-android`'s `recorder` module and called only from Rust (no capability names it). `earshot-android`'s `recording::Recorder` waits for earlier stops to reach the plugin, asks for the microphone (and notifications on Android 13+), only then reads the clock and begins the session, and starts the service with the session id. Every stop names its session and the service ignores a stop for another; a start for another session while one records is refused (`busy`, or `FAIL_BUSY` from the service). Every `onStartCommand` calls `startForeground` first, because Android ends an app that does not answer `startForegroundService`. Nothing calls `Recorder::start` yet: T10.4 makes meetings.
- **Stamping** is the shared rule (`earshot_core::capture::PacketStamper`, also used by the WASAPI live source and raw replay), with the clock read at the JNI entry as the horizon: a chunk stamped later than its arrival is stamped at the previous end. The service picks one timestamp source per session at its first chunk.
- **Manifest:** `RECORD_AUDIO`, `FOREGROUND_SERVICE`, `FOREGROUND_SERVICE_MICROPHONE`, `POST_NOTIFICATIONS`, `WAKE_LOCK`, and the service with `foregroundServiceType="microphone"`. (`INTERNET` joined in T10.4g, for model downloads only.)
- **Release builds:** R8 keeps `CaptureService`'s class name and native methods (`proguard-rules.pro`); the JNI symbols must be in the library's dynamic symbol table (`llvm-readelf --dyn-symbols` on `libearshot_android_lib.so` lists `Java_io_github_pitslug_earshot_CaptureService_nativeChunk` and `_nativeFailed`).
- **Timestamps** are the monotonic clock: `AudioRecord.getTimestamp(TIMEBASE_MONOTONIC)` or `System.nanoTime()` on the Kotlin side, `CLOCK_MONOTONIC` for the session origin in Rust.

### Phone checks for recording

These need the phone and a build that can start a recording (T10.4). None has run yet. For each, `adb logcat -s earshot-capture` should stay quiet, the app must not close, and the notification "Earshot is recording" must be shown exactly while a recording runs.

1. **Stop, then start at once.** Stop a recording and start the next within a second. The new recording must hear audio, and the old one's stop must not end it (the service ignores a stop for another session, and `stopSelfResult` keeps a start that is still queued).
2. **Start while recording.** Ask for a second start while one records. It must be refused (`busy` from the plugin, or `FAIL_BUSY` from the service, which ends that session with an error). The first recording goes on.
3. **Stop with the app in the background.** Start a recording, switch to another app, then stop it. The recording must end and the notification go. If the app was put in the background before the service became a foreground service, the lifecycle cancels that session (`CaptureLifecycle`, a set of cancelled sessions) and its start ends without recording; the app must not close.
4. **No audio.** A service that cannot reach Rust (for example a missing native method) must end the session within `FIRST_AUDIO_DEADLINE` (5 s) with `CaptureError::NoAudio`, not leave it open and silent.

## Thermal and power readings (T10.4e)

- **Where:** the crate `earshot-device-android` (`PhoneThermal`, `PhonePower`: the runtime's `ThermalSource` and `PowerSource`) over the Kotlin object `DeviceReadings`. Nothing reads them until T10.4.
- **How:** `MainActivity.onCreate` and `CaptureService.onCreate` call `DeviceReadings.start` (the first successful call counts), which hands Rust the application context through the static native method `nativeInit`. Rust reads both values once, then a poller thread (`earshot-device-readings`) calls the static Kotlin `thermalStatus` (`PowerManager.getCurrentThermalStatus`, API 29+) and `plugged` (the sticky `ACTION_BATTERY_CHANGED` intent's `EXTRA_PLUGGED`, or `NO_BATTERY` when `EXTRA_PRESENT` is false) every `POLL_INTERVAL` (5 s, a judgement): two binder calls every 5 s for the life of the process. `PhoneThermal` and `PhonePower` read the last answers from memory, and answer only while the readings are started and the last poll is at most `STALE_AFTER` (15 s, a judgement) old; a start whose poller could not be spawned resets them to "not asked". The poller attaches as a daemon thread and logs once under `earshot-device` if it cannot. Kotlin returns Android's own numbers; what they mean is the crate's pure `thermal_from_status` and `power_from_plugged`. Below API 29, before `start`, after a failed call, or for a value Android may add later, the answer is Unknown (a cool device on mains for the policy); `started()` tells "never started" apart. A start that fails (any `Throwable`, so readings never affect capture) is logged once under logcat tag `earshot-device`.
- **No permission:** neither read needs one; the manifest is unchanged.
- **Release builds:** R8 keeps `DeviceReadings`'s class name, `nativeInit`, `thermalStatus` and `plugged`; `cargo xtask android build` reads `lib/arm64-v8a/libearshot_android_lib.so` out of the APK it just built and fails unless it exports every `pub extern "system" fn Java_*` of the Android adapter crates (`xtask::android::JNI_SOURCES`, checked with the NDK's `llvm-readelf --dyn-symbols`).

## Vault documents (T10.5bb)

- **Path:** the Obsidian vault on the phone is a folder the person grants with the system folder picker (T10.5bc). `earshot-vault-android`'s `SafVaultFs` writes notes there through `Documents`; the real one is `TreeDocuments` over `android::JniCalls`, whose every call is one static function of the Kotlin `SafDocuments` object (`gen/android/app/src/main/java/io/github/pitslug/earshot/SafDocuments.kt`): one `DocumentsContract` or `ContentResolver` call each, rows back as plain string arrays. Every rule (what a row means, looking for a created document's row in the folder's listing and deleting it when it cannot be read back, putting a rename back under its new id, null or 0 times as no time, a delete succeeding when the listing no longer holds the document) is Rust, in `provider.rs`, tested on the host. Absence is read from a folder's listing, never from an exception: through a tree URI `ExternalStorageProvider` probably raises `IllegalArgumentException` for a missing document, not `FileNotFoundException`.
- **Init:** Rust needs the Java VM, the `SafDocuments` class and the application context, from `SafDocuments.nativeInit(context)`, which answers whether Rust is ready. Its caller is the vault plugin's `load` (T10.5bc); until then nothing calls it and every call answers "not ready".
- **Threads:** every call is a blocking binder call into the provider, so an export never runs on Android's main thread. A call attaches its thread to the Java VM for its own duration; a caller running a whole export holds one `android::Attachment` (`android::attach`) instead.
- **Errors:** a Java exception is cleared and only its class is read (`EXCEPTION_KINDS`: `FileNotFoundException` -> not found, `SecurityException` -> permission denied, `UnsupportedOperationException` -> unsupported, `IllegalArgumentException` -> invalid input, `OutOfMemoryError` -> out of memory, any other `IOException` or anything else -> other). Messages, which can hold a note's name, are never read.
- **Permissions:** none. A SAF grant is per tree URI, taken by the picker (T10.5bc).
- **Release builds:** R8 keeps `SafDocuments` and its static functions (`proguard-rules.pro`); `llvm-readelf --dyn-symbols` on `libearshot_android_lib.so` lists `Java_io_github_pitslug_earshot_SafDocuments_nativeInit`.

### Phone checks for the vault

None has run yet; they need T10.5bc's folder setting and T10.5's export.

1. **Hidden names.** Confirm the provider lists dot-prefixed documents in a child query: the export's temps and aside copies are named `.<note>.<pid>-<n>.earshot-tmp` / `.earshot-old`, and a name check that cannot see them would miss them. Export one meeting twice (the second is a replace); both must succeed, and a file manager showing hidden files must find no `.earshot-tmp` or `.earshot-old` file left in the folder.
2. **No time.** Confirm the chosen folder's provider gives `COLUMN_LAST_MODIFIED` for a new file; a provider that gives none is refused as a vault (no folder clock).
3. **What a missing document raises.** In a throwaway debug build, on a document of the chosen tree: delete it, delete the same id again, then query the deleted id, catching each exception and logging only `e.javaClass.name` (never the message, which can hold the name). Record the classes here. Whatever they are, the export must still work, because absence comes from the folder's listing.

### Phone checks for sharing a note

None has run yet. They need a build with T10.5 and no vault folder chosen (Settings, Obsidian vault).

1. **A long note as a file.** Export a meeting whose note is over 100 KB (`SHARE_TEXT_MAX_BYTES`, about two hours of talk) to Obsidian, Google Drive and Gmail in turn. Each must receive the whole note as a `.md` file named after the meeting, and the app must not close. A second share of the same meeting must also work while the first app still holds the file (each share has its own subfolder and URI).
2. **A note just under 100 KB as text.** Export a meeting whose note is just under the limit to any app that takes text. It must arrive whole as text, without a "transaction too large" error in `adb logcat`.
3. **Nothing lingers.** A day after a file share, restart the app: `adb shell run-as io.github.pitslug.earshot ls cache/shared-notes` must list nothing older than a day.

## Third-party notices (T10.6d)

- **What:** `assets/licences/third-party-notices.txt`, assembled by `cargo xtask android build` (`xtask::android::notices`, with the installer's rules from `bundle::notices`): the crates of `earshot-android`'s Android tree, the Rust standard library, native code (whisper.cpp, llama.cpp, SQLite, ONNX Runtime, the NDK's libc++), the phone UI's npm packages and the Gradle runtime classpath. The APK must hold exactly the bytes this checkout assembles; after the first Gradle run the classpath must be the hand list `GRADLE_LIBRARIES`, each library under the licence its POM declares.
- **On the phone:** Settings, About, "Third-party notices" reads the file through Android's asset manager (`earshot_device_android::app_asset`, command `third_party_notices`).

### Phone checks for the notices

None has run yet.

1. **The text shows.** Open Settings, About, "Third-party notices". The page must show the notices (its first line starts "# Third-party notices: Earshot"), scroll to the licence texts at the end, and the Android Back must return to Settings. No error banner.

## Not covered

- The engines are built into the APK and its libraries carried since T10.4f, but nothing on the phone has loaded a model or ONNX Runtime yet (T10.4).
- Building on an ARM64 Windows host: `android_env` names the NDK's `windows-x86_64` prebuilt folder, which is the only one the NDK ships for Windows. It runs under emulation on the Surface, untested.
