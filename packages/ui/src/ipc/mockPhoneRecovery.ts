// The phone's recovery notice for the browser preview and the tests (T10.4n). Its rules follow
// earshot-android's `phone_recovered_recordings` and `phone_recovered_seen`: every read answers
// each notice still held, and only `phoneRecoveredSeen` lets one go.

import type { RecoveredRecording } from "./ipc";
import type { PhoneRecoveryIpc } from "./phone";

export type MockPhoneRecoveryOptions = {
  /** The recordings start-up recovery saved (none by default). */
  recovered?: RecoveredRecording[];
};

/** A recovery notice held in memory. */
export function createMockPhoneRecovery(options: MockPhoneRecoveryOptions = {}): PhoneRecoveryIpc {
  let held: RecoveredRecording[] = (options.recovered ?? []).map((r) => ({ ...r }));
  return {
    phoneRecoveredRecordings: async () => held.map((r) => ({ ...r })),
    phoneRecoveredSeen: async (meeting) => {
      held = held.filter((r) => r.meeting !== meeting);
    },
  };
}
