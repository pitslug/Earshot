// The phone's vault folder for the browser preview and the tests (T10.5bc). It runs none of
// earshot-android's rules (the tree URI, the grant, the export's checks): a choice is kept as
// given, and `usable` is whatever the option says.

import type { PhoneVaultIpc, PhoneVaultView } from "./phone";

export type MockPhoneVaultOptions = {
  /** The folder kept at the start: its name, and whether it can be written to. */
  chosen?: { name: string; usable: boolean };
  /** What the picker answers: a folder's name, or `null` for a closed picker. */
  picks?: string | null;
};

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
  };
}
