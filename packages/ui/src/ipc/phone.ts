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

/** Where the phone's recording screen is (earshot-android's `ScreenState`, T10.4h). */
export type PhoneRecordingState = "idle" | "starting" | "recording" | "stopping" | "ended";

/** What the recording screen shows (earshot-android's `PhoneRecordingView`, T10.4h; the shape
 * pinned by `fixtures/ui/phone_recording_view_cases.json`): the audio heard so far, the mic's
 * level over the last 100 ms (dBFS, `null` before the first reading and after the end), whether
 * the voice-activity indicator is on, and why the last recording ended by itself (fixed copy). */
export type PhoneRecordingView = {
  state: PhoneRecordingState;
  elapsed_ms: number;
  level_dbfs: number | null;
  speaking: boolean;
  problem: string | null;
};

/** The phone's recording commands (earshot-android's `start_phone_recording`,
 * `stop_phone_recording`, `phone_recording`, T10.4h). Nothing they record is kept. */
export interface PhoneRecordingIpc {
  /** Starts recording; answers once it runs (after the person answered the microphone prompt). */
  startPhoneRecording(): Promise<PhoneRecordingView>;
  /** Stop; never waits for the end. */
  stopPhoneRecording(): Promise<PhoneRecordingView>;
  /** What the recording screen shows now. */
  phoneRecording(): Promise<PhoneRecordingView>;
}

/** The third-party notices the APK carries (earshot-android's `third_party_notices`, T10.6d). */
export interface PhoneAboutIpc {
  /** The notices as text, read from the APK. */
  thirdPartyNotices(): Promise<string>;
}

/** An about part that has nothing: every notices read is refused with `NOT_ON_PHONE`. */
export const NO_ABOUT: PhoneAboutIpc = {
  thirdPartyNotices: () => Promise.reject(new IpcFailure(NOT_ON_PHONE)),
};

/** The phone's recording commands, by their names in `PhoneRecordingIpc`. */
export const PHONE_RECORDING_COMMANDS = ["startPhoneRecording", "stopPhoneRecording", "phoneRecording"] as const;

/** The commands only the phone registers, by their names in `PhoneVaultIpc`,
 * `PhoneRecordingIpc` and `PhoneAboutIpc`. */
export const PHONE_ONLY_COMMANDS = [
  "phoneVault",
  "choosePhoneVault",
  "clearPhoneVault",
  "exportPhoneMeeting",
  ...PHONE_RECORDING_COMMANDS,
  "thirdPartyNotices",
] as const;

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
  // The Obsidian vault folder (T10.5bc), the recording screen (T10.4h) and the third-party
  // notices (T10.6d).
  ...PHONE_ONLY_COMMANDS,
] as const;

/** The desktop's commands the phone registers. */
type SharedCommand = Exclude<(typeof PHONE_COMMANDS)[number], (typeof PHONE_ONLY_COMMANDS)[number]>;

/** What the phone can ask of Rust. */
export type PhoneIpc = Pick<Ipc, SharedCommand> & PhoneVaultIpc & PhoneRecordingIpc & PhoneAboutIpc;

/** The whole `Ipc` the phone's app runs on: the desktop's, refused outside the phone's
 * commands, and the phone's own. */
export type PhoneAppIpc = Ipc & PhoneVaultIpc & PhoneRecordingIpc & PhoneAboutIpc;

/** Every other command's answer on the phone: fixed copy in the app's error shape. */
export const NOT_ON_PHONE: IpcError = {
  kind: "not_on_phone",
  message: "This is not available on the phone yet.",
  retryable: false,
};

/** A whole `Ipc` that reaches `base` only for `PHONE_COMMANDS`, and `vault`, `recording` and
 * `about` (the third-party notices; `NO_ABOUT` when not given) for the phone's own:
 * every other command rejects with `NOT_ON_PHONE` and every event subscribes to nothing. The
 * command names come from the generated bindings (only their names are read here). The browser
 * preview wraps the mock with it, so the preview reaches what the phone reaches. */
export function phoneIpc(
  base: Pick<Ipc, SharedCommand>,
  vault: PhoneVaultIpc,
  recording: PhoneRecordingIpc,
  about: PhoneAboutIpc = NO_ABOUT,
): PhoneAppIpc {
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
  ipc.startPhoneRecording = () => recording.startPhoneRecording();
  ipc.stopPhoneRecording = () => recording.stopPhoneRecording();
  ipc.phoneRecording = () => recording.phoneRecording();
  ipc.thirdPartyNotices = () => about.thirdPartyNotices();
  return ipc as unknown as PhoneAppIpc;
}
