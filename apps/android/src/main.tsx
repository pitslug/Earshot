import { type PhoneAppIpc, PhoneRoot, androidBackButton, createAndroidIpc, isTauri, phoneIpc } from "@earshot/ui";
import { StrictMode } from "react";
import { createRoot } from "react-dom/client";

// The Android app (T10.2b2): bottom tabs Meetings | Record | Settings over the commands
// `earshot-android` registers. Inside the Tauri webview it talks to Rust; in a plain browser
// (`pnpm --filter @earshot/android dev`) it previews on the desktop preview's sample data, behind
// the same allow-list (`phoneIpc`), so the preview reaches only what the phone reaches. The mock
// is loaded only here, with a dynamic import, so the app's own bundle starts without it.
//
// Preview-only options (T10.2d): `?notes=1` marks the second sample meeting's summary out of
// date and kept private, so the detail's notes can be seen; `?many=1` adds older meetings, a
// week apart, so the list scrolls (to check its end clears the raised Record button).
// `?vault=<name>` starts with that Obsidian vault folder chosen, and `?vaultLost=1` with it no
// longer writable (T10.5bc). The recording screen (T10.4h) runs on a mock recorder that records
// nothing; `?recordFails=1` makes its recordings end by themselves after 5 s, with the phone's
// words for a microphone that could not be used. The models page (T10.4g) runs on a mock that
// downloads nothing (its bytes follow the clock); `?modelsHeld=1` starts with the speech helpers
// downloaded and Parakeet 110M partly, and `?modelFails=1` makes every Whisper base.en download
// fail with the phone's words for a network problem. `?unfinished=1` marks the second sample
// meeting's cleanup as not completed, so its page offers Finish (T10.4m), which runs 5 s on a mock
// that finishes nothing; `?finishFails=1` makes it end with the phone's words for a failed one.
// `?recovered=1` starts with a recovery notice for the second sample meeting on the list (T10.4n).
// `?damaged=1` shows the damaged-items banner with a few damaged kinds and sync on, so Details
// offers Repair (T10.8e2b, as the desktop preview's). The Summaries section (T10.9b) runs on a
// mock with two invented computers and nothing chosen; `?waiting=1` shows the second sample
// meeting waiting for a computer to write its summary (the banner with Stop), and
// `?keystoreFails=1` makes the API key's secure storage unreadable.
const params = new URLSearchParams(window.location.search);

async function previewIpc(): Promise<PhoneAppIpc> {
  const {
    createMockIpc,
    createMockPhoneAbout,
    createMockPhoneFinish,
    createMockPhoneModels,
    createMockPhoneRecorder,
    createMockPhoneRecovery,
    createMockPhoneSummaries,
    createMockPhoneVault,
    sampleDetail,
    sampleMeetings,
  } =
    await import("@earshot/ui/preview");
  const now = Date.now();
  const samples = sampleMeetings(now);
  const older =
    params.get("many") === "1"
      ? Array.from({ length: 16 }, (_, i) => ({
          ...samples[i % samples.length],
          id: `0190f1a2-0000-7000-8000-${String(900 + i).padStart(12, "0")}`,
          started_at_ms: now - (i + 2) * 7 * 24 * 3_600_000,
          state: "Ready" as const,
        }))
      : [];
  if (params.get("unfinished") === "1") samples[1] = { ...samples[1], state: "Unprocessed" };
  const item = samples[1];
  const notes = params.get("notes") === "1";
  const vault = params.get("vault");
  const waiting = params.get("waiting") === "1";
  return phoneIpc(
    createMockIpc({
      now,
      meetings: [...samples, ...older],
      details: notes ? { [item.id]: { ...sampleDetail(item), summary_stale: true } } : {},
      keptLocal: notes ? [item.id] : [],
      waitingFor: waiting ? { [item.id]: "Waiting for Invented desk to write the summary." } : {},
      // The phone's Sync section (T10.8d): its words, and a join that does not start sync.
      sync: { phone: true },
      ...(params.get("damaged") === "1"
        ? { damaged: { counts: { meetings: 1, parts: 3, voice: 1 }, syncOn: true, switchesOff: { voice: true, words: false } } }
        : {}),
    }),
    createMockPhoneVault({ chosen: vault === null ? undefined : { name: vault, usable: params.get("vaultLost") !== "1" } }),
    createMockPhoneRecorder(
      params.get("recordFails") === "1"
        ? {
            failAfter: {
              ms: 5_000,
              problem: "The recording stopped because Earshot could not use the microphone. Try again.",
            },
          }
        : {},
    ),
    {
      about: createMockPhoneAbout(),
      models: createMockPhoneModels({
        held: params.get("modelsHeld") === "1" ? { "speech-helpers": 38_882_946, "parakeet-tdt-110m": 120_000_000 } : {},
        fail:
          params.get("modelFails") === "1"
            ? {
                "base.en":
                  "The download stopped because of a network problem. Try again: it carries on from where it stopped.",
              }
            : {},
      }),
      finish: createMockPhoneFinish(
        params.get("finishFails") === "1"
          ? { problem: "The recording is saved, but Earshot could not finish the transcript or find the speakers." }
          : {},
      ),
      recovery: createMockPhoneRecovery(
        params.get("recovered") === "1" ? { recovered: [{ meeting: item.id, saved_ms: 125_000 }] } : {},
      ),
      summaries: createMockPhoneSummaries({ keystoreFails: params.get("keystoreFails") === "1" }),
    },
  );
}

const tauri = isTauri();
const ipc = tauri ? createAndroidIpc() : await previewIpc();

const root = document.getElementById("root");
if (!root) throw new Error("index.html has no #root");

createRoot(root).render(
  <StrictMode>
    <PhoneRoot ipc={ipc} backButton={tauri ? androidBackButton : undefined} />
  </StrictMode>,
);
