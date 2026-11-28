use std::cell::RefCell;
use std::path::PathBuf;

use earshot_core::asr::{BackendKind, CancelToken};
use earshot_net::{DenyReason, NetError};

use super::*;
use crate::archive::ExtractError;
use crate::catalogue::{HELPERS_MODEL, Install, InstallState, ModelDownloadError, manifest_id_in};
use crate::download::{DownloadError, Outcome};
use crate::model_check::{LADDERS, Scope};
use crate::testutil::TempDir;

fn phone() -> &'static Catalogue {
    catalogue().expect("the phone's catalogue parses")
}

#[test]
fn phone_models_catalogue_lists_the_cpu_ladder_and_the_android_helpers() {
    let names = model_names(phone());
    // Written out: what the phone offers today (T10.4g).
    assert_eq!(
        names,
        [
            HELPERS_MODEL,
            "parakeet-tdt-0.6b-v2",
            "parakeet-tdt-110m",
            "base.en"
        ]
    );
    // And derived: the speech helpers, then the in-person ladder on the CPU (English), as the
    // model check and `in_person::choose_in_person` read it.
    let ladder = LADDERS
        .iter()
        .find(|l| l.backend == BackendKind::Cpu && l.scope == Scope::English)
        .unwrap();
    let derived: Vec<&str> = std::iter::once(HELPERS_MODEL)
        .chain(ladder.models.iter().copied())
        .collect();
    assert_eq!(names, derived);
    // The phone's helpers are the Android set: models only, no ONNX Runtime library.
    let helpers = phone().model(HELPERS_MODEL).unwrap();
    for id in &helpers.artefacts {
        let a = phone().artefact(id).unwrap();
        assert!(
            a.sets.iter().any(|s| s == HELPERS_SET_ANDROID),
            "{id} is not a phone helper"
        );
        assert!(!a.id.contains("onnxruntime"), "{id}");
    }
    assert_eq!(phone().models_of(ModelKind::NpuVersion).count(), 0);
}

#[test]
fn phone_models_catalogue_list_has_sizes_titles_and_install_state() {
    let dir = TempDir::new("phone-models-list");
    let models = ModelDir::new(dir.0.as_path());
    let list = list(phone(), &models, &[]).unwrap();
    assert_eq!(
        list.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(),
        model_names(phone())
    );
    for m in &list {
        assert_eq!(m.size, phone().download_size(&m.name).unwrap());
        assert!(m.size > 0);
        assert_eq!(m.state, InstallState::Missing);
        assert_eq!(m.held, 0);
        assert!(!m.removable, "{} holds nothing to remove", m.name);
        // The user sees display names only, never a manifest id.
        assert_eq!(m.title, crate::catalogue::display_name(&m.name));
        assert_eq!(manifest_id_in(&m.title), None, "{}", m.title);
    }
    assert_eq!(list[0].title, "Speech helpers");
}

/// A fetch that writes a file of the expected size (sparse: no bytes are produced) and records
/// what it was asked for. Nothing here opens a connection.
fn fake_fetch(asked: &RefCell<Vec<(String, PathBuf)>>) -> Box<FetchFn<'_>> {
    Box::new(move |url, dest, exp, _cancel, progress| {
        asked
            .borrow_mut()
            .push((url.as_str().to_owned(), dest.to_owned()));
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        std::fs::File::create(dest)
            .unwrap()
            .set_len(exp.size)
            .unwrap();
        progress(exp.size, exp.size);
        Ok(Outcome::Downloaded { resumed_from: 0 })
    })
}

#[test]
fn phone_models_download_goes_through_the_catalogue_and_refuses_other_models() {
    let dir = TempDir::new("phone-models-download");
    let models = ModelDir::new(dir.0.as_path());
    let asked = RefCell::new(Vec::new());
    let cancel = CancelToken::new();
    // A model of the manifest that the phone does not offer: nothing is fetched.
    for name in [
        "small.en",
        "parakeet-tdt-0.6b-v3",
        "qwen3.5-4b-q4_k_m",
        "no-such-model",
    ] {
        let e = download(
            phone(),
            &models,
            name,
            &cancel,
            &mut |_, _| {},
            &mut *fake_fetch(&asked),
        )
        .unwrap_err();
        assert!(
            matches!(
                e,
                ModelDownloadError::Catalogue(CatalogueError::UnknownModel(_))
            ),
            "{name}: {e:?}"
        );
    }
    assert!(asked.borrow().is_empty());
    // An offered one: each artefact's manifest URL, into the models folder, through the
    // catalogue's own download (sizes and progress over the whole model).
    let mut seen = Vec::new();
    download(
        phone(),
        &models,
        "base.en",
        &cancel,
        &mut |done, total| seen.push((done, total)),
        &mut *fake_fetch(&asked),
    )
    .unwrap();
    let a = &phone().artefacts_of("base.en").unwrap()[0];
    assert_eq!(*asked.borrow(), [(a.url.clone(), a.file(&models).unwrap())]);
    assert!(a.file(&models).unwrap().starts_with(dir.0.as_path()));
    assert_eq!(seen.last(), Some(&(a.size, a.size)));
    let after = list(phone(), &models, &[]).unwrap();
    let base = after.iter().find(|m| m.name == "base.en").unwrap();
    assert_eq!(base.state, InstallState::Installed);
    assert_eq!(base.held, base.size);
}

#[test]
fn phone_models_catalogue_removal_refuses_what_the_phone_keeps() {
    let dir = TempDir::new("phone-models-remove");
    let models = ModelDir::new(dir.0.as_path());
    let asked = RefCell::new(Vec::new());
    let cancel = CancelToken::new();
    for name in ["parakeet-tdt-110m", "base.en"] {
        download(
            phone(),
            &models,
            name,
            &cancel,
            &mut |_, _| {},
            &mut *fake_fetch(&asked),
        )
        .unwrap();
    }
    let listed = list(phone(), &models, &[]).unwrap();
    let removable = |name: &str| listed.iter().find(|m| m.name == name).unwrap().removable;
    assert!(removable("parakeet-tdt-110m"));
    // The fallback is always kept (`Catalogue::remove`), and so are the speech helpers.
    assert!(!removable("base.en"));
    assert!(!removable(HELPERS_MODEL));
    // A model a meeting uses is kept while it does.
    let in_use = vec!["parakeet-tdt-110m".to_owned()];
    let busy = list(phone(), &models, &in_use).unwrap();
    assert!(
        !busy
            .iter()
            .find(|m| m.name == "parakeet-tdt-110m")
            .unwrap()
            .removable
    );
    let e = remove(phone(), &models, "parakeet-tdt-110m", &in_use).unwrap_err();
    assert!(matches!(e, CatalogueError::Chosen(_)), "{e:?}");
    assert_eq!(
        catalogue_refusal(&e).message,
        "A meeting is still using Parakeet 110M. Remove it when the meeting has finished."
    );
    for kept in ["base.en", HELPERS_MODEL] {
        let e = remove(phone(), &models, kept, &[]).unwrap_err();
        assert!(matches!(e, CatalogueError::Chosen(_)), "{e:?}");
        let r = catalogue_refusal(&e);
        assert_eq!(r.kind, "model_in_use");
        assert!(r.message.starts_with("Earshot needs "), "{}", r.message);
        assert_eq!(manifest_id_in(&r.message), None, "{}", r.message);
    }
    // A model the phone does not offer is refused, even when the manifest has it.
    let e = remove(phone(), &models, "small.en", &[]).unwrap_err();
    assert!(matches!(e, CatalogueError::UnknownModel(_)), "{e:?}");
    assert_eq!(catalogue_refusal(&e).message, UNKNOWN_MODEL);
    let removed = remove(phone(), &models, "parakeet-tdt-110m", &[]).unwrap();
    assert!(removed.bytes_freed > 0);
    let after = list(phone(), &models, &[]).unwrap();
    assert_eq!(
        after
            .iter()
            .find(|m| m.name == "parakeet-tdt-110m")
            .unwrap()
            .state,
        InstallState::Missing
    );
}

fn failed(error: DownloadError) -> ModelDownloadError {
    ModelDownloadError::Download {
        artefact: "whisper-base.en".into(),
        error,
    }
}

const URL: &str = "https://huggingface.co/x/resolve/abc/ggml-base.en.bin";

#[test]
fn phone_models_download_failures_are_fixed_copy() {
    let io = || std::io::Error::other("C:\\secret\\path");
    let cases: Vec<(ModelDownloadError, &str, bool)> = vec![
        (
            failed(DownloadError::Io {
                what: "writing C:\\models\\whisper\\ggml-base.en.bin.part".into(),
                error: io(),
            }),
            DISK_COPY,
            false,
        ),
        (
            failed(DownloadError::Verification {
                url: URL.into(),
                detail: "sha256".into(),
            }),
            MISMATCH_COPY,
            true,
        ),
        (
            failed(DownloadError::TooLong {
                url: URL.into(),
                total: 1,
            }),
            MISMATCH_COPY,
            true,
        ),
        (
            failed(DownloadError::Interrupted {
                url: URL.into(),
                done: 1,
                total: 2,
                reason: "reset".into(),
            }),
            NETWORK_COPY,
            true,
        ),
        (
            failed(DownloadError::Request {
                url: URL.into(),
                error: NetError::NotAllowed {
                    url: URL.into(),
                    reason: DenyReason::HostNotAllowed,
                },
            }),
            NETWORK_COPY,
            true,
        ),
        (
            failed(DownloadError::Setup("tls".into())),
            NOT_THIS_VERSION_COPY,
            false,
        ),
        (
            failed(DownloadError::Manifest("bad".into())),
            NOT_THIS_VERSION_COPY,
            false,
        ),
        (
            ModelDownloadError::Catalogue(CatalogueError::UnknownModel("small.en".into())),
            NOT_THIS_VERSION_COPY,
            false,
        ),
        (
            ModelDownloadError::Extract {
                artefact: "pyannote-segmentation-3.0".into(),
                error: ExtractError::Io {
                    what: "writing C:\\models\\x".into(),
                    error: io(),
                },
            },
            DISK_COPY,
            true,
        ),
        (
            ModelDownloadError::Extract {
                artefact: "pyannote-segmentation-3.0".into(),
                error: ExtractError::InUse {
                    file: PathBuf::from("C:\\models\\x"),
                    error: io(),
                },
            },
            IN_USE_COPY,
            true,
        ),
        (
            ModelDownloadError::Extract {
                artefact: "pyannote-segmentation-3.0".into(),
                error: ExtractError::Refused("bad tar".into()),
            },
            NOT_THIS_VERSION_COPY,
            false,
        ),
    ];
    for (e, copy, retryable) in &cases {
        let r = download_refusal(e);
        assert_eq!(r.message, *copy, "{e:?}");
        assert_eq!(r.retryable, *retryable, "{e:?}");
        assert_eq!(r.retryable, e.retryable(), "{e:?}");
        assert_eq!(r.kind, "download_failed");
        for word in ["http", "C:\\", ".bin", "whisper", "huggingface", "secret"] {
            assert!(!r.message.contains(word), "{word} in {}", r.message);
        }
    }
    let status = download_refusal(&failed(DownloadError::Status {
        url: URL.into(),
        status: 503,
    }));
    assert_eq!(
        status.message,
        "The download server answered with an error (HTTP 503). Try again later."
    );
    let cancelled = download_refusal(&failed(DownloadError::Cancelled { done: 1, total: 2 }));
    assert_eq!(cancelled.kind, "cancelled");
    // The phone's copy speaks of the phone, never a computer.
    for copy in [
        DISK_COPY,
        MISMATCH_COPY,
        NETWORK_COPY,
        NO_SERVER_COPY,
        NOT_THIS_VERSION_COPY,
        IN_USE_COPY,
        MODEL_FILES_COPY,
        UNKNOWN_MODEL,
    ] {
        assert!(!copy.contains("computer"), "{copy}");
        assert!(!copy.contains("  "), "{copy}");
        assert!(!copy.contains('\u{2014}'), "{copy}");
    }
}

#[test]
fn phone_models_catalogue_refusals_name_models_by_display_name_only() {
    let r = catalogue_refusal(&CatalogueError::Manifest("broken at C:\\x".into()));
    assert_eq!(r.message, MODEL_FILES_COPY);
    let r = catalogue_refusal(&CatalogueError::Io {
        path: PathBuf::from("C:\\models\\x"),
        error: "denied".into(),
    });
    assert_eq!(r.message, MODEL_FILES_COPY);
    let r = catalogue_refusal(&CatalogueError::Chosen("parakeet-tdt-0.6b-v2".into()));
    assert_eq!(manifest_id_in(&r.message), None, "{}", r.message);
}

#[test]
fn phone_models_catalogue_install_state_is_the_catalogues() {
    // The list reads the catalogue's own size check, so a partial download shows its bytes.
    let dir = TempDir::new("phone-models-partial");
    let models = ModelDir::new(dir.0.as_path());
    let a = &phone().artefacts_of("parakeet-tdt-110m").unwrap()[0];
    let part = crate::download::part_path(&a.file(&models).unwrap());
    std::fs::create_dir_all(part.parent().unwrap()).unwrap();
    std::fs::write(&part, b"0123").unwrap();
    let listed = list(phone(), &models, &[]).unwrap();
    let m = listed
        .iter()
        .find(|m| m.name == "parakeet-tdt-110m")
        .unwrap();
    let Install { state, held, .. } = phone().install_state(&models, &m.name).unwrap();
    assert_eq!((m.state, m.held), (state, held));
    assert_eq!(m.state, InstallState::Partial);
    assert_eq!(m.held, 4);
    // Bytes held can be removed.
    assert!(m.removable);
}
