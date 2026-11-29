// The phone's recording screen for the browser preview and the tests (T10.4h). It runs none of
// earshot-android's rules (no microphone, no meter): the time heard is the clock since the start,
// and the level and voice activity follow a fixed pattern of that time, so the preview moves.

import type { IpcError } from "./ipc";
import { IpcFailure } from "./ipc";
import type { PhoneRecordingIpc, PhoneRecordingView } from "./phone";

export type MockPhoneRecorderOptions = {
  /** The clock (ms) the time heard is read from. */
  now?: () => number;
  /** Every start is refused with this error. */
  refuse?: IpcError;
  /** The recording ends by itself this long after it started, with this fixed copy. */
  failAfter?: { ms: number; problem: string };
  /** The view's note (fixed copy) from the start of a recording on. */
  note?: string;
  /** After a recording ends its cleanup runs this long (`finishing`), then leaves `note`, with
   * the id 1 and the recording's start as its meeting's. */
  cleanup?: { ms: number; note: string | null };
};

/** The cleanup notes the mock's Record screen acknowledged, in order (tests). */
export type MockPhoneRecorder = PhoneRecordingIpc & { seenNotes: number[] };

/** The mock's level while it "speaks", and between. */
export const MOCK_SPEAKING_DBFS = -18;
export const MOCK_QUIET_DBFS = -55;

/** Whether the mock "speaks" `ms` after the start: 2 s of speech, then 1 s of quiet. */
export function mockSpeaking(ms: number): boolean {
  return ms % 3_000 < 2_000;
}

const IDLE: PhoneRecordingView = {
  state: "idle",
  elapsed_ms: 0,
  level_dbfs: null,
  speaking: false,
  problem: null,
  note: null,
  note_id: null,
  note_recorded_ms: null,
  finishing: false,
};

/** A recorder that records nothing. */
export function createMockPhoneRecorder(options: MockPhoneRecorderOptions = {}): MockPhoneRecorder {
  const seenNotes: number[] = [];
  const now = options.now ?? (() => Date.now());
  let view: PhoneRecordingView = { ...IDLE };
  let startedAt = 0;
  let stopping = false;
  // When the last recording's cleanup ends (ms on `now`), while one runs.
  let cleanupEndsAt: number | null = null;
  const ended = (elapsed: number, problem: string | null): PhoneRecordingView => {
    const cleanup = options.cleanup;
    cleanupEndsAt = cleanup === undefined ? null : now() + cleanup.ms;
    return {
      state: "ended",
      elapsed_ms: elapsed,
      level_dbfs: null,
      speaking: false,
      problem,
      note: options.note ?? null,
      note_id: null,
      note_recorded_ms: null,
      finishing: cleanup !== undefined,
    };
  };
  const current = (): PhoneRecordingView => {
    if (cleanupEndsAt !== null && now() >= cleanupEndsAt) {
      cleanupEndsAt = null;
      const note = options.cleanup?.note ?? null;
      view =
        note === null
          ? { ...view, finishing: false }
          : { ...view, finishing: false, note, note_id: 1, note_recorded_ms: startedAt };
    }
    if (view.state !== "recording" && view.state !== "stopping") return { ...view };
    const elapsed = Math.max(0, now() - startedAt);
    if (stopping && view.state === "stopping") {
      // The end arrives at the first look after Stop.
      view = ended(view.elapsed_ms, null);
      stopping = false;
      return { ...view };
    }
    const fail = options.failAfter;
    if (fail !== undefined && elapsed >= fail.ms) {
      view = ended(fail.ms, fail.problem);
      return { ...view };
    }
    const speaking = mockSpeaking(elapsed);
    view = {
      ...view,
      elapsed_ms: elapsed,
      level_dbfs: speaking ? MOCK_SPEAKING_DBFS : MOCK_QUIET_DBFS,
      speaking,
    };
    return { ...view };
  };
  return {
    startPhoneRecording: async () => {
      if (view.state === "recording" || view.state === "stopping") return current();
      if (options.refuse !== undefined) throw new IpcFailure(options.refuse);
      startedAt = now();
      stopping = false;
      view = {
        state: "recording",
        elapsed_ms: 0,
        level_dbfs: null,
        speaking: false,
        problem: null,
        note: options.note ?? null,
        note_id: null,
        note_recorded_ms: null,
        finishing: false,
      };
      return { ...view };
    },
    stopPhoneRecording: async () => {
      if (view.state === "recording") {
        current();
        if (view.state === "recording") {
          view = { ...view, state: "stopping" };
          stopping = true;
        }
      }
      return { ...view };
    },
    phoneRecording: async () => current(),
    phoneRecordingNoteSeen: async (id: number) => {
      seenNotes.push(id);
    },
    seenNotes,
  };
}
