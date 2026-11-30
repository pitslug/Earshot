// The phone's `Ipc` (T10.2b2). `earshot-android` registers only some of the desktop's commands,
// plus a few of its own (`PHONE_ONLY_COMMANDS`, T10.5bc); the phone's screens must call nothing
// else, and shared code that asks for anything else gets a fixed refusal instead of a Tauri error
// about an unknown command.

import { commands } from "./bindings";
import type { OnlineRowView, ProviderChoice, StepChoice, StepView } from "./bindings";
import { EVENT_METHODS, type Ipc, type IpcError, IpcFailure, type LinkChoice, type RecoveredRecording } from "./ipc";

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

/** What the recording screen shows (earshot-android's `PhoneRecordingView`, T10.4h, T10.4; the
 * shape pinned by `fixtures/ui/phone_recording_view_cases.json`): the audio heard so far, the
 * mic's level over the last 100 ms (dBFS, `null` before the first reading and after the end),
 * whether the voice-activity indicator is on, why the last recording ended by itself (fixed
 * copy), a note about a meeting outside its recording (fixed copy: a speech library replaced
 * while it starts or records, otherwise a meeting's cleanup left or failed), and whether a
 * meeting's cleanup runs now (the screen asks again every few seconds meanwhile). */
export type PhoneRecordingView = {
  state: PhoneRecordingState;
  elapsed_ms: number;
  level_dbfs: number | null;
  speaking: boolean;
  problem: string | null;
  note: string | null;
  /** The cleanup note's id, acknowledged by the Record screen once drawn (`null` otherwise). */
  note_id: number | null;
  /** When the cleanup note's meeting started (Unix ms), shown beside it (`null` otherwise). */
  note_recorded_ms: number | null;
  finishing: boolean;
};

/** The phone's recording commands (earshot-android's `start_phone_recording`,
 * `stop_phone_recording`, `phone_recording`, T10.4h): since T10.4 a start records an in-person
 * meeting, kept on the phone. */
export interface PhoneRecordingIpc {
  /** Starts recording; answers once it runs (after the person answered the microphone prompt). */
  startPhoneRecording(): Promise<PhoneRecordingView>;
  /** Stop; never waits for the end. */
  stopPhoneRecording(): Promise<PhoneRecordingView>;
  /** What the recording screen shows now. */
  phoneRecording(): Promise<PhoneRecordingView>;
  /** The Record screen has drawn the cleanup note `id` (T10.4); nothing else marks it seen. */
  phoneRecordingNoteSeen(id: number): Promise<void>;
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
export const PHONE_RECORDING_COMMANDS = [
  "startPhoneRecording",
  "stopPhoneRecording",
  "phoneRecording",
  "phoneRecordingNoteSeen",
] as const;

/** A model's files on the phone (earshot-android's `Installed`, T10.4g). */
export type PhoneModelInstalled = "yes" | "partly" | "no";

/** One model on the phone's models page (earshot-android's `PhoneModelItem`, T10.4g; the shape
 * pinned by `fixtures/ui/phone_models_view_cases.json`). `name` is what the commands take and is
 * never shown; `title` is the name the user sees. `held` is the bytes held, while it downloads the
 * bytes the download has reported; `problem` is why its last download failed (fixed copy). */
export type PhoneModelItem = {
  name: string;
  title: string;
  size: number;
  installed: PhoneModelInstalled;
  held: number;
  removable: boolean;
  downloading: boolean;
  problem: string | null;
};

/** The phone's models page (earshot-android's `PhoneModelsView`, T10.4g): the models, and the
 * bytes still to download over those not downloaded (each size less what it holds). */
export type PhoneModelsView = { models: PhoneModelItem[]; to_download: number };

/** The phone's model downloads (earshot-android's `phone_models`, `download_phone_model`,
 * `stop_phone_model_download`, `remove_phone_model`, T10.4g). Each answers the page as it is. */
export interface PhoneModelsIpc {
  /** What the phone needs, with sizes, what is downloaded and each download's progress. */
  phoneModels(): Promise<PhoneModelsView>;
  /** Starts downloading `model`; answers at once. */
  downloadPhoneModel(model: string): Promise<PhoneModelsView>;
  /** Stops `model`'s download; what arrived is kept, so Download carries on from there. */
  stopPhoneModelDownload(model: string): Promise<PhoneModelsView>;
  /** Removes `model`'s files from the phone. */
  removePhoneModel(model: string): Promise<PhoneModelsView>;
}

/** The phone's model commands, by their names in `PhoneModelsIpc`. */
export const PHONE_MODEL_COMMANDS = [
  "phoneModels",
  "downloadPhoneModel",
  "stopPhoneModelDownload",
  "removePhoneModel",
] as const;

/** What a meeting's page shows of its finish (earshot-android's `PhoneFinishView`, T10.4m; the
 * shape pinned by `fixtures/ui/phone_finish_view_cases.json`): whether its cleanup runs now (a
 * finish, or the cleanup after its recording; never while it records), how the app's last finish
 * of it ended when it did not finish it, and a note about that finish (fixed copy each). */
export type PhoneFinishView = { finishing: boolean; problem: string | null; note: string | null };

/** Finishing a meeting whose cleanup did not complete (earshot-android's `finish_phone_meeting`,
 * `phone_meeting_finish`, T10.4m). */
export interface PhoneFinishIpc {
  /** Runs the cleanup again on `meeting`; answers while it runs (a refusal rejects). */
  finishPhoneMeeting(meeting: string): Promise<PhoneFinishView>;
  /** What `meeting`'s page shows of its finish now. */
  phoneMeetingFinish(meeting: string): Promise<PhoneFinishView>;
}

/** The finish commands, by their names in `PhoneFinishIpc`. */
export const PHONE_FINISH_COMMANDS = ["finishPhoneMeeting", "phoneMeetingFinish"] as const;

/** The recovery notice on the phone (earshot-android's `phone_recovered_recordings`,
 * `phone_recovered_seen`, T10.4n): unlike the desktop's `recoveredRecordings`, which hands each
 * notice over once as it is asked, the phone keeps a notice until the meeting list says it drew
 * it, so one the screen never drew is not lost. */
export interface PhoneRecoveryIpc {
  /** The recordings start-up recovery saved whose notice the list has not drawn yet (the
   * desktop's `RecoveredRecording` shape). */
  phoneRecoveredRecordings(): Promise<RecoveredRecording[]>;
  /** The meeting list has drawn `meeting`'s notice; nothing else marks it shown. */
  phoneRecoveredSeen(meeting: string): Promise<void>;
}

/** The recovery commands, by their names in `PhoneRecoveryIpc`. */
export const PHONE_RECOVERY_COMMANDS = ["phoneRecoveredRecordings", "phoneRecoveredSeen"] as const;

/** The services the phone's online row can pick (T10.9b): Claude Code and Codex run only on a
 * computer. */
export type PhoneServiceChoice = "AnthropicApi" | "OwnServer";

/** The phone's Summaries section (earshot-android's `PhoneSummariesView`, T10.9b): the order in
 * the desktop's shapes, the one online row (only the two services the phone runs), the endpoint
 * and whether an Anthropic key is saved for its address (never the key), and fixed copy for a
 * Keystore that could not be read and for a stored pick of Claude Code or Codex. */
export type PhoneSummariesView = {
  steps: StepView[];
  offered: StepView[];
  online: OnlineRowView;
  notes: string[];
  max_steps: number;
  devices_problem: string | null;
  endpoint: { provider: ProviderChoice; url: string; model: string };
  anthropic_url: string;
  /** The stored address's host (`null` without a usable address): what the disclosure names. */
  endpoint_host: string | null;
  /** Whether the stored address is this device or the local network (no disclosure then). */
  endpoint_local: boolean;
  key_saved: boolean;
  key_problem: string | null;
  agent_cli_note: string | null;
};

/** Who writes the phone's summaries (earshot-android's `phone_summaries`,
 * `set_phone_summary_order`, `pick_phone_service`, `set_phone_api_key`, `remove_phone_api_key`,
 * T10.9b). Only the section's opening lists the computers (a request to the relay); a change
 * answers the section read without listing, or `null` when that read failed (the change is
 * stored all the same). */
export interface PhoneSummariesIpc {
  /** The section as it is now; the relay is asked for the computers (while sync is on) only
   * when `computers` (a meeting's page reads the order alone). */
  phoneSummaries(computers: boolean): Promise<PhoneSummariesView>;
  /** Stores the order of `steps`, with the endpoint's address and model when given. */
  setPhoneSummaryOrder(
    steps: StepChoice[],
    endpoint: { url: string; model: string } | null,
  ): Promise<PhoneSummariesView | null>;
  /** Picks the one online service. */
  pickPhoneService(service: PhoneServiceChoice): Promise<PhoneSummariesView | null>;
  /** Stores the Anthropic API key in Android Keystore; it is never sent back. */
  setPhoneApiKey(key: string): Promise<PhoneSummariesView | null>;
  /** Removes the Anthropic API key. */
  removePhoneApiKey(): Promise<PhoneSummariesView | null>;
}

/** The summaries commands, by their names in `PhoneSummariesIpc`. */
export const PHONE_SUMMARY_COMMANDS = [
  "phoneSummaries",
  "setPhoneSummaryOrder",
  "pickPhoneService",
  "setPhoneApiKey",
  "removePhoneApiKey",
] as const;

/** The commands only the phone registers, by their names in `PhoneVaultIpc`,
 * `PhoneRecordingIpc`, `PhoneAboutIpc`, `PhoneModelsIpc`, `PhoneFinishIpc`, `PhoneRecoveryIpc`
 * and `PhoneSummariesIpc`. */
export const PHONE_ONLY_COMMANDS = [
  "phoneVault",
  "choosePhoneVault",
  "clearPhoneVault",
  "exportPhoneMeeting",
  ...PHONE_RECORDING_COMMANDS,
  "thirdPartyNotices",
  ...PHONE_MODEL_COMMANDS,
  ...PHONE_FINISH_COMMANDS,
  ...PHONE_RECOVERY_COMMANDS,
  ...PHONE_SUMMARY_COMMANDS,
] as const;

/** The desktop's Sync page commands the phone registers (T10.8d): join with a pairing code, the
 * devices, the voiceprint and Dictionary switches, this phone's name (T10.8q) and removing the
 * phone. Setting up the first
 * device, pairing codes for others and the rest stay on the desktop. */
export const PHONE_SYNC_COMMANDS = [
  "syncView",
  "syncDevices",
  "joinSync",
  "setSyncVoiceprints",
  "setSyncDictionary",
  "setSyncDeviceName",
  "removeSyncDevice",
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
  // Pairing and the Sync section (T10.8d): the desktop's Sync page commands the phone has.
  ...PHONE_SYNC_COMMANDS,
  // Damaged items (T10.8e2b): the desktop's banner, Details and Repair from sync.
  "damagedItems",
  "repairFromSync",
  "damageBanner",
  "dismissDamageBanner",
  // The waiting banner's Stop (T10.9b).
  "stopWaitingSummary",
  // The Obsidian vault folder (T10.5bc), the recording screen (T10.4h), the third-party
  // notices (T10.6d) and the models page (T10.4g).
  ...PHONE_ONLY_COMMANDS,
] as const;

/** The desktop's commands the phone registers. */
type SharedCommand = Exclude<(typeof PHONE_COMMANDS)[number], (typeof PHONE_ONLY_COMMANDS)[number]>;

/** The desktop's events the phone sends: what a sync tick brought, by id (T10.8e), and what the
 * damaged-items banner and Repair show (T10.8e2b). Every other event subscribes to nothing on the
 * phone. */
export const PHONE_EVENTS = ["onSyncEvent", "onDamageEvent"] as const;

/** The desktop's events the phone sends. */
type SharedEvent = (typeof PHONE_EVENTS)[number];

/** What the phone can ask of Rust. */
export type PhoneIpc = Pick<Ipc, SharedCommand | SharedEvent> &
  PhoneVaultIpc &
  PhoneRecordingIpc &
  PhoneAboutIpc &
  PhoneModelsIpc &
  PhoneFinishIpc &
  PhoneRecoveryIpc &
  PhoneSummariesIpc;

/** The whole `Ipc` the phone's app runs on: the desktop's, refused outside the phone's
 * commands, and the phone's own. */
export type PhoneAppIpc = Ipc &
  PhoneVaultIpc &
  PhoneRecordingIpc &
  PhoneAboutIpc &
  PhoneModelsIpc &
  PhoneFinishIpc &
  PhoneRecoveryIpc &
  PhoneSummariesIpc;

/** Every other command's answer on the phone: fixed copy in the app's error shape. */
export const NOT_ON_PHONE: IpcError = {
  kind: "not_on_phone",
  message: "This is not available on the phone yet.",
  retryable: false,
};

/** The model commands where no models were given to `phoneIpc`: every one refused with
 * `NOT_ON_PHONE`, as an unregistered command. */
export const NO_PHONE_MODELS: PhoneModelsIpc = {
  phoneModels: () => Promise.reject(new IpcFailure(NOT_ON_PHONE)),
  downloadPhoneModel: () => Promise.reject(new IpcFailure(NOT_ON_PHONE)),
  stopPhoneModelDownload: () => Promise.reject(new IpcFailure(NOT_ON_PHONE)),
  removePhoneModel: () => Promise.reject(new IpcFailure(NOT_ON_PHONE)),
};

/** The finish commands where none were given to `phoneIpc`: each refused with `NOT_ON_PHONE`. */
export const NO_PHONE_FINISH: PhoneFinishIpc = {
  finishPhoneMeeting: () => Promise.reject(new IpcFailure(NOT_ON_PHONE)),
  phoneMeetingFinish: () => Promise.reject(new IpcFailure(NOT_ON_PHONE)),
};

/** The recovery commands where none were given to `phoneIpc`: each refused with `NOT_ON_PHONE`. */
export const NO_PHONE_RECOVERY: PhoneRecoveryIpc = {
  phoneRecoveredRecordings: () => Promise.reject(new IpcFailure(NOT_ON_PHONE)),
  phoneRecoveredSeen: () => Promise.reject(new IpcFailure(NOT_ON_PHONE)),
};

/** The summaries commands where none were given to `phoneIpc`: each refused with `NOT_ON_PHONE`. */
export const NO_PHONE_SUMMARIES: PhoneSummariesIpc = {
  phoneSummaries: () => Promise.reject(new IpcFailure(NOT_ON_PHONE)),
  setPhoneSummaryOrder: () => Promise.reject(new IpcFailure(NOT_ON_PHONE)),
  pickPhoneService: () => Promise.reject(new IpcFailure(NOT_ON_PHONE)),
  setPhoneApiKey: () => Promise.reject(new IpcFailure(NOT_ON_PHONE)),
  removePhoneApiKey: () => Promise.reject(new IpcFailure(NOT_ON_PHONE)),
};

/** The phone's own commands `phoneIpc` may be given besides the vault and the recorder: the
 * third-party notices (T10.6d, `NO_ABOUT` when not given), the models page (T10.4g,
 * `NO_PHONE_MODELS` when not given), finishing a meeting (T10.4m, `NO_PHONE_FINISH`), the
 * recovery notice (T10.4n, `NO_PHONE_RECOVERY`) and the Summaries section (T10.9b,
 * `NO_PHONE_SUMMARIES`). */
export type PhoneIpcExtras = {
  about?: PhoneAboutIpc;
  models?: PhoneModelsIpc;
  finish?: PhoneFinishIpc;
  recovery?: PhoneRecoveryIpc;
  summaries?: PhoneSummariesIpc;
};

/** A whole `Ipc` that reaches `base` only for `PHONE_COMMANDS` and `PHONE_EVENTS`, and `vault`, `recording` and
 * `extras` (`PhoneIpcExtras`) for the phone's own:
 * every other command rejects with `NOT_ON_PHONE` and every other event subscribes to nothing. The
 * command names come from the generated bindings (only their names are read here). The browser
 * preview wraps the mock with it, so the preview reaches what the phone reaches. */
export function phoneIpc(
  base: Pick<Ipc, SharedCommand | SharedEvent>,
  vault: PhoneVaultIpc,
  recording: PhoneRecordingIpc,
  {
    about = NO_ABOUT,
    models = NO_PHONE_MODELS,
    finish = NO_PHONE_FINISH,
    recovery = NO_PHONE_RECOVERY,
    summaries = NO_PHONE_SUMMARIES,
  }: PhoneIpcExtras = {},
): PhoneAppIpc {
  const ipc: Record<string, unknown> = {};
  for (const name of Object.keys(commands)) {
    ipc[name] = () => Promise.reject(new IpcFailure(NOT_ON_PHONE));
  }
  for (const name of EVENT_METHODS) {
    ipc[name] = () => Promise.resolve(() => {});
  }
  ipc.onSyncEvent = (handler: Parameters<Ipc["onSyncEvent"]>[0]) => base.onSyncEvent(handler);
  ipc.onDamageEvent = (handler: Parameters<Ipc["onDamageEvent"]>[0]) => base.onDamageEvent(handler);
  ipc.damagedItems = () => base.damagedItems();
  ipc.repairFromSync = () => base.repairFromSync();
  ipc.damageBanner = () => base.damageBanner();
  ipc.dismissDamageBanner = () => base.dismissDamageBanner();
  ipc.stopWaitingSummary = (meeting: string) => base.stopWaitingSummary(meeting);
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
  ipc.syncView = () => base.syncView();
  ipc.syncDevices = () => base.syncDevices();
  ipc.joinSync = (address: string, code: string) => base.joinSync(address, code);
  ipc.setSyncVoiceprints = (on: boolean) => base.setSyncVoiceprints(on);
  ipc.setSyncDictionary = (on: boolean) => base.setSyncDictionary(on);
  ipc.setSyncDeviceName = (name: string) => base.setSyncDeviceName(name);
  ipc.removeSyncDevice = () => base.removeSyncDevice();
  ipc.phoneVault = () => vault.phoneVault();
  ipc.choosePhoneVault = () => vault.choosePhoneVault();
  ipc.clearPhoneVault = () => vault.clearPhoneVault();
  ipc.exportPhoneMeeting = (meeting: string) => vault.exportPhoneMeeting(meeting);
  ipc.startPhoneRecording = () => recording.startPhoneRecording();
  ipc.stopPhoneRecording = () => recording.stopPhoneRecording();
  ipc.phoneRecording = () => recording.phoneRecording();
  ipc.phoneRecordingNoteSeen = (id: number) => recording.phoneRecordingNoteSeen(id);
  ipc.thirdPartyNotices = () => about.thirdPartyNotices();
  ipc.phoneModels = () => models.phoneModels();
  ipc.downloadPhoneModel = (model: string) => models.downloadPhoneModel(model);
  ipc.stopPhoneModelDownload = (model: string) => models.stopPhoneModelDownload(model);
  ipc.removePhoneModel = (model: string) => models.removePhoneModel(model);
  ipc.finishPhoneMeeting = (meeting: string) => finish.finishPhoneMeeting(meeting);
  ipc.phoneMeetingFinish = (meeting: string) => finish.phoneMeetingFinish(meeting);
  ipc.phoneRecoveredRecordings = () => recovery.phoneRecoveredRecordings();
  ipc.phoneRecoveredSeen = (meeting: string) => recovery.phoneRecoveredSeen(meeting);
  ipc.phoneSummaries = (computers: boolean) => summaries.phoneSummaries(computers);
  ipc.setPhoneSummaryOrder = (steps: StepChoice[], endpoint: { url: string; model: string } | null) =>
    summaries.setPhoneSummaryOrder(steps, endpoint);
  ipc.pickPhoneService = (service: PhoneServiceChoice) => summaries.pickPhoneService(service);
  ipc.setPhoneApiKey = (key: string) => summaries.setPhoneApiKey(key);
  ipc.removePhoneApiKey = () => summaries.removePhoneApiKey();
  return ipc as unknown as PhoneAppIpc;
}
