// The phone's vault folder for the browser preview and the tests (T10.5bc). It runs none of
// earshot-android's rules (the tree URI, the grant, the export's checks): a choice is kept as
// given, and `usable` is whatever the option says. An export (T10.5c) answers with a note path
// while a folder is chosen and with `null` (shared) while none is, unless told to refuse.

import { type IpcError, IpcFailure } from "./ipc";
import type { PhoneExportDone, PhoneVaultIpc, PhoneVaultView } from "./phone";

export type MockPhoneVaultOptions = {
  /** The folder kept at the start: its name, and whether it can be written to. */
  chosen?: { name: string; usable: boolean };
  /** What the picker answers: a folder's name, or `null` for a closed picker. */
  picks?: string | null;
  /** What every export answers with instead of its result. */
  exportRefusal?: IpcError;
};

/** The note path the mock's export answers with for `meeting`. */
export function mockNotePath(meeting: string): string {
  return `Meetings/${meeting}.md`;
}

/** The folder the preview's picker chooses unless told otherwise. */
export const MOCK_PICKED_FOLDER = "Obsidian";

/** A phone vault folder kept in memory. */
export function createMockPhoneVault(options: MockPhoneVaultOptions = {}): PhoneVaultIpc {
  let view: PhoneVaultView =
    options.chosen === undefined ? { name: null, usable: false } : { ...options.chosen };
  const picks = options.picks === undefined ? MOCK_PICKED_FOLDER : options.picks;
  return {
    phoneVault: async () => ({ ...view }),
    choosePhoneVault: async () => {
      if (picks === null) return null;
      view = { name: picks, usable: true };
      return { ...view };
    },
    clearPhoneVault: async () => {
      view = { name: null, usable: false };
      return { ...view };
    },
    exportPhoneMeeting: async (meeting): Promise<PhoneExportDone> => {
      if (options.exportRefusal !== undefined) throw new IpcFailure(options.exportRefusal);
      return { note_path: view.name === null ? null : mockNotePath(meeting) };
    },
  };
}
