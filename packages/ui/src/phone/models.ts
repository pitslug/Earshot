// The phone's models section on Settings (T10.4g): its words and the pure rules of what each
// model's line says. The section itself is in PhoneShell.tsx, with the phone's touch rules.

import type { PhoneModelItem } from "../ipc";
import { formatSize } from "../settings/copy";

/** The models section's heading. */
export const PHONE_MODELS_HEADING = "Models";
/** What the models section says above its list. */
export const PHONE_MODELS_INTRO =
  "The phone transcribes with these models. They download from the internet, and nothing about your meetings is sent. They are large: a Wi-Fi network is best.";
/** What the section says of the bytes still to download, before and while anything downloads. */
export function toDownloadLine(bytes: number): string {
  return bytes > 0 ? `Still to download: ${formatSize(bytes)}` : "Every model is downloaded.";
}
/** The buttons. */
export const PHONE_MODEL_DOWNLOAD = "Download";
export const PHONE_MODEL_CONTINUE = "Continue download";
export const PHONE_MODEL_STOP = "Stop";
export const PHONE_MODEL_REMOVE = "Remove";
/** How often the section asks Rust for progress while a model downloads (a judgement: Rust
 * hears progress at most every 250 ms). */
export const MODELS_POLL_MS = 1_000;

/** A share of `size` as a whole percentage, never 100 before the end. */
function percent(held: number, size: number): number {
  if (size <= 0) return 0;
  const p = Math.floor((held / size) * 100);
  return held < size ? Math.min(p, 99) : 100;
}

/** What a model's line says under its name. */
export function modelStateLine(m: PhoneModelItem): string {
  const size = formatSize(m.size);
  if (m.downloading) return `Downloading: ${percent(m.held, m.size)}% of ${size}`;
  if (m.installed === "yes") return `Downloaded (${size})`;
  if (m.installed === "partly") return `Partly downloaded: ${percent(m.held, m.size)}% of ${size}`;
  return `Not downloaded (${size})`;
}

/** The Download button's words for a model: Continue download when bytes are held. */
export function downloadLabel(m: PhoneModelItem): string {
  return m.installed === "partly" ? PHONE_MODEL_CONTINUE : PHONE_MODEL_DOWNLOAD;
}

/** A button's spoken name: its words and the model's. */
export function modelButtonName(words: string, m: PhoneModelItem): string {
  return `${words} ${m.title}`;
}
