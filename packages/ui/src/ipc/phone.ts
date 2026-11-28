// The phone's `Ipc` (T10.2b2). `earshot-android` registers only some of the desktop's commands,
// plus a few of its own (`PHONE_ONLY_COMMANDS`, T10.5bc); the phone's screens must call nothing
// else, and shared code that asks for anything else gets a fixed refusal instead of a Tauri error
// about an unknown command.

import { commands } from "./bindings";
import { EVENT_METHODS, type Ipc, type IpcError, IpcFailure, type LinkChoice } from "./ipc";

/** The Obsidian vault folder on the phone (T10.5bc): its name, `null` when none is chosen, and
 * whether it can be written to now (false when none is chosen, or when the phone no longer holds
 * the grant or the folder fails the export's checks). */
export type PhoneVaultView = { name: string | null; usable: boolean };

/** What an export on the phone did (T10.5c): the note's path inside the vault folder, or `null`
 * when no folder is chosen and the note went to the share sheet. */
export type PhoneExportDone = { note_path: string | null };

/** The phone's own commands (earshot-android's `phone_vault`, `choose_phone_vault`,
 * `clear_phone_vault`, `export_phone_meeting`), which the desktop does not have. */
export interface PhoneVaultIpc {
  /** The vault folder as it is now. */
  phoneVault(): Promise<PhoneVaultView>;
  /** Opens Android's folder picker and keeps the folder chosen; `null` when the picker was closed. */
  choosePhoneVault(): Promise<PhoneVaultView | null>;
  /** Forgets the vault folder. */
  clearPhoneVault(): Promise<PhoneVaultView>;
  /** Exports `meeting` to the vault folder, or to the share sheet when none is chosen (T10.5c). */
  exportPhoneMeeting(meeting: string): Promise<PhoneExportDone>;
}

/** The commands only the phone registers, by their names in `PhoneVaultIpc`. */
export const PHONE_ONLY_COMMANDS = ["phoneVault", "choosePhoneVault", "clearPhoneVault", "exportPhoneMeeting"] as const;

/** The commands `earshot-android` registers (`apps/android/src-tauri`), by their `Ipc` (or
 * `PhoneVaultIpc`) names. A command joins this list in the same commit as its registration
 * there. */
export const PHONE_COMMANDS = [
  "listMeetings",
  "getMeeting",
  "appInfo",
  // The Speakers tab (T10.2c).
  "listPersons",
  "linkSpeaker",
  "saveVoice",
  "ignoreSpeaker",
  "unignoreSpeaker",
  "notThisPerson",
  "speakerSample",
  // The Obsidian vault folder (T10.5bc).
  ...PHONE_ONLY_COMMANDS,
] as const;

/** The desktop's commands the phone registers. */
type SharedCommand = Exclude<(typeof PHONE_COMMANDS)[number], (typeof PHONE_ONLY_COMMANDS)[number]>;

/** What the phone can ask of Rust. */
export type PhoneIpc = Pick<Ipc, SharedCommand> & PhoneVaultIpc;

/** The whole `Ipc` the phone's app runs on: the desktop's, refused outside the phone's
 * commands, and the phone's own. */
export type PhoneAppIpc = Ipc & PhoneVaultIpc;

/** Every other command's answer on the phone: fixed copy in the app's error shape. */
export const NOT_ON_PHONE: IpcError = {
  kind: "not_on_phone",
  message: "This is not available on the phone yet.",
  retryable: false,
};

/** A whole `Ipc` that reaches `base` only for `PHONE_COMMANDS`, and `vault` for the phone's own:
 * every other command rejects with `NOT_ON_PHONE` and every event subscribes to nothing. The
 * command names come from the generated bindings (only their names are read here). The browser
 * preview wraps the mock with it, so the preview reaches what the phone reaches. */
export function phoneIpc(base: Pick<Ipc, SharedCommand>, vault: PhoneVaultIpc): PhoneAppIpc {
  const ipc: Record<string, unknown> = {};
  for (const name of Object.keys(commands)) {
    ipc[name] = () => Promise.reject(new IpcFailure(NOT_ON_PHONE));
  }
  for (const name of EVENT_METHODS) {
    ipc[name] = () => Promise.resolve(() => {});
  }
  ipc.listMeetings = () => base.listMeetings();
  ipc.getMeeting = (meeting: string) => base.getMeeting(meeting);
  ipc.appInfo = () => base.appInfo();
  ipc.listPersons = () => base.listPersons();
  ipc.linkSpeaker = (meeting: string, speaker: string, choice: LinkChoice) => base.linkSpeaker(meeting, speaker, choice);
  ipc.saveVoice = (meeting: string, speaker: string, choice: LinkChoice) => base.saveVoice(meeting, speaker, choice);
  ipc.ignoreSpeaker = (meeting: string, speaker: string) => base.ignoreSpeaker(meeting, speaker);
  ipc.unignoreSpeaker = (meeting: string, speaker: string) => base.unignoreSpeaker(meeting, speaker);
  ipc.notThisPerson = (meeting: string, speaker: string) => base.notThisPerson(meeting, speaker);
  ipc.speakerSample = (meeting: string, speaker: string) => base.speakerSample(meeting, speaker);
  ipc.phoneVault = () => vault.phoneVault();
  ipc.choosePhoneVault = () => vault.choosePhoneVault();
  ipc.clearPhoneVault = () => vault.clearPhoneVault();
  ipc.exportPhoneMeeting = (meeting: string) => vault.exportPhoneMeeting(meeting);
  return ipc as unknown as PhoneAppIpc;
}
