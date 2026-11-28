import { type Ipc, PhoneRoot, createAndroidIpc, isTauri, phoneIpc } from "@earshot/ui";
import { StrictMode } from "react";
import { createRoot } from "react-dom/client";

// The Android app (T10.2b2): bottom tabs Meetings | Record | Settings over the commands
// `earshot-android` registers. Inside the Tauri webview it talks to Rust; in a plain browser
// (`pnpm --filter @earshot/android dev`) it previews on the desktop preview's sample data, behind
// the same allow-list (`phoneIpc`), so the preview reaches only what the phone reaches. The mock
// is loaded only here, with a dynamic import, so the app's own bundle starts without it.
async function previewIpc(): Promise<Ipc> {
  const { createMockIpc } = await import("@earshot/ui/preview");
  return phoneIpc(createMockIpc({ now: Date.now() }));
}

const ipc = isTauri() ? createAndroidIpc() : await previewIpc();

const root = document.getElementById("root");
if (!root) throw new Error("index.html has no #root");

createRoot(root).render(
  <StrictMode>
    <PhoneRoot ipc={ipc} />
  </StrictMode>,
);
