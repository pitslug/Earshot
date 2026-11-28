// The phone's models page for the browser preview and the tests (T10.4g). It downloads nothing:
// a download's bytes follow the clock at a fixed rate from its start. Its rules follow
// earshot-android's `ModelJobs` and earshot-runtime's `phone_models`: Remove only for a model
// holding bytes that is neither the speech helpers nor Whisper base.en (always kept) and is not
// downloading; Stop keeps what arrived; a model the page does not list is refused.

import type { IpcError } from "./ipc";
import { IpcFailure } from "./ipc";
import type { PhoneModelItem, PhoneModelsIpc, PhoneModelsView } from "./phone";

/** The models the phone offers, as earshot-runtime's `phone_models::model_names` lists them,
 * with the manifest's sizes. */
export const MOCK_PHONE_MODELS: readonly { name: string; title: string; size: number }[] = [
  { name: "speech-helpers", title: "Speech helpers", size: 38_882_946 },
  { name: "parakeet-tdt-0.6b-v2", title: "Parakeet 0.6B v2", size: 2_510_000_000 },
  { name: "parakeet-tdt-110m", title: "Parakeet 110M", size: 478_000_000 },
  { name: "base.en", title: "Whisper base.en", size: 147_964_211 },
];

/** Models the phone always keeps (earshot-runtime's `phone_models`). */
const KEPT = ["speech-helpers", "base.en"];

/** The mock's download rate (bytes per ms of the clock). */
export const MOCK_DOWNLOAD_BYTES_PER_MS = 20_000;

export type MockPhoneModelsOptions = {
  /** The clock (ms) downloads follow. */
  now?: () => number;
  /** Bytes already held by model name (a whole size is downloaded). */
  held?: Record<string, number>;
  /** Every download of these models fails with this copy when it starts. */
  fail?: Record<string, string>;
  /** Every list is refused with this error. */
  refuse?: IpcError;
};

/** The words the mock refuses an unlisted model with (earshot-android's `NOT_OFFERED_COPY`). */
export const MOCK_NOT_OFFERED: IpcError = {
  kind: "unknown_model",
  message: "That model is not offered on the phone.",
  retryable: false,
};

/** The words the mock refuses Remove with while it downloads. */
export const MOCK_REMOVE_WHILE_DOWNLOADING: IpcError = {
  kind: "busy",
  message: "This model is downloading. Stop the download first, then remove it.",
  retryable: true,
};

/** The bytes still to download (earshot-android's `models::to_download`). */
export function mockToDownload(models: PhoneModelItem[]): number {
  return models.filter((m) => m.installed !== "yes").reduce((sum, m) => sum + Math.max(0, m.size - m.held), 0);
}

/** A models page that downloads nothing. */
export function createMockPhoneModels(options: MockPhoneModelsOptions = {}): PhoneModelsIpc {
  const now = options.now ?? (() => Date.now());
  const held = new Map<string, number>(Object.entries(options.held ?? {}));
  const running = new Map<string, { from: number; at: number }>();
  const problems = new Map<string, string>();
  const size = (name: string) => MOCK_PHONE_MODELS.find((m) => m.name === name)?.size ?? 0;
  // A running download that has finished by the clock ends here.
  const settle = () => {
    for (const [name, r] of running) {
      const done = Math.min(size(name), r.from + (now() - r.at) * MOCK_DOWNLOAD_BYTES_PER_MS);
      if (done >= size(name)) {
        running.delete(name);
        held.set(name, size(name));
      }
    }
  };
  const bytes = (name: string): number => {
    const r = running.get(name);
    if (r === undefined) return Math.min(size(name), held.get(name) ?? 0);
    return Math.min(size(name), r.from + (now() - r.at) * MOCK_DOWNLOAD_BYTES_PER_MS);
  };
  const view = (): PhoneModelsView => {
    settle();
    const models = MOCK_PHONE_MODELS.map((m): PhoneModelItem => {
        const h = bytes(m.name);
        const downloading = running.has(m.name);
        const kept = held.get(m.name) ?? 0;
        return {
          name: m.name,
          title: m.title,
          size: m.size,
          installed: kept >= m.size ? "yes" : kept > 0 || downloading ? "partly" : "no",
          held: h,
          removable: kept > 0 && !downloading && !KEPT.includes(m.name),
          downloading,
          problem: problems.get(m.name) ?? null,
        };
      });
    return { models, to_download: mockToDownload(models) };
  };
  const listed = (name: string) => {
    if (!MOCK_PHONE_MODELS.some((m) => m.name === name)) throw new IpcFailure(MOCK_NOT_OFFERED);
  };
  return {
    phoneModels: async () => {
      if (options.refuse !== undefined) throw new IpcFailure(options.refuse);
      return view();
    },
    downloadPhoneModel: async (model) => {
      listed(model);
      settle();
      problems.delete(model);
      const fail = options.fail?.[model];
      if (fail !== undefined) problems.set(model, fail);
      else if (!running.has(model)) running.set(model, { from: held.get(model) ?? 0, at: now() });
      return view();
    },
    stopPhoneModelDownload: async (model) => {
      settle();
      const r = running.get(model);
      if (r !== undefined) {
        held.set(model, bytes(model));
        running.delete(model);
      }
      return view();
    },
    removePhoneModel: async (model) => {
      listed(model);
      settle();
      if (running.has(model)) throw new IpcFailure(MOCK_REMOVE_WHILE_DOWNLOADING);
      held.delete(model);
      problems.delete(model);
      return view();
    },
  };
}
