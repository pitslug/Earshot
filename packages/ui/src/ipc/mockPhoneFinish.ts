// Finishing a meeting for the browser preview and the tests (T10.4m). It finishes nothing: a
// finish runs for a fixed time on the clock and then ends, with the problem it was given or none.
// Its rules follow earshot-android's `FinishJobs`: a meeting already finishing starts nothing, a
// new finish forgets the last one's problem, and the problem shows only once it has ended.

import { IpcFailure, type IpcError } from "./ipc";
import type { PhoneFinishIpc, PhoneFinishView } from "./phone";

/** How long a mock finish runs (ms of the clock). */
export const MOCK_FINISH_MS = 5_000;

export type MockPhoneFinishOptions = {
  /** The clock (ms) finishes follow. */
  now?: () => number;
  /** How long each finish runs (default `MOCK_FINISH_MS`). */
  ms?: number;
  /** How every finish ends (fixed copy), none when it finished the meeting. */
  problem?: string;
  /** The note every finish carries (fixed copy), none by default. */
  note?: string;
  /** Every Finish is refused with this error. */
  refuse?: IpcError;
};

/** Finishes from memory. */
export function createMockPhoneFinish(options: MockPhoneFinishOptions = {}): PhoneFinishIpc {
  const now = options.now ?? Date.now;
  const ms = options.ms ?? MOCK_FINISH_MS;
  const runs = new Map<string, number>();
  const view = (meeting: string): PhoneFinishView => {
    const until = runs.get(meeting);
    if (until === undefined) return { finishing: false, problem: null, note: null };
    const note = options.note ?? null;
    if (now() < until) return { finishing: true, problem: null, note };
    return { finishing: false, problem: options.problem ?? null, note };
  };
  return {
    finishPhoneMeeting: async (meeting) => {
      if (view(meeting).finishing) return view(meeting);
      if (options.refuse !== undefined) throw new IpcFailure(options.refuse);
      runs.set(meeting, now() + ms);
      return view(meeting);
    },
    phoneMeetingFinish: async (meeting) => view(meeting),
  };
}
