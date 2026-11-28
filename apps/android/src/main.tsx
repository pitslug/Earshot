import { type Ipc, PhoneRoot, androidBackButton, createAndroidIpc, isTauri, phoneIpc } from "@earshot/ui";
import { StrictMode } from "react";
import { createRoot } from "react-dom/client";

// The Android app (T10.2b2): bottom tabs Meetings | Record | Settings over the commands
// `earshot-android` registers. Inside the Tauri webview it talks to Rust; in a plain browser
// (`pnpm --filter @earshot/android dev`) it previews on the desktop preview's sample data, behind
// the same allow-list (`phoneIpc`), so the preview reaches only what the phone reaches. The mock
// is loaded only here, with a dynamic import, so the app's own bundle starts without it.
//
// Preview-only options (T10.2d): `?centreRecord=1` shows Record as the raised centre button the
// owner is comparing; `?notes=1` marks the second sample meeting's summary out of date and kept
// on the user's computers, so the detail's notes can be seen.
const params = new URLSearchParams(window.location.search);

async function previewIpc(): Promise<Ipc> {
  const { createMockIpc, sampleDetail, sampleMeetings } = await import("@earshot/ui/preview");
  const now = Date.now();
  if (params.get("notes") !== "1") return phoneIpc(createMockIpc({ now }));
  const item = sampleMeetings(now)[1];
  return phoneIpc(
    createMockIpc({
      now,
      details: { [item.id]: { ...sampleDetail(item), summary_stale: true } },
      keptLocal: [item.id],
    }),
  );
}

const tauri = isTauri();
const ipc = tauri ? createAndroidIpc() : await previewIpc();

const root = document.getElementById("root");
if (!root) throw new Error("index.html has no #root");

createRoot(root).render(
  <StrictMode>
    <PhoneRoot
      ipc={ipc}
      backButton={tauri ? androidBackButton : undefined}
      centreRecord={!tauri && params.get("centreRecord") === "1"}
    />
  </StrictMode>,
);
