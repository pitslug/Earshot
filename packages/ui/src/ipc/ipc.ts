// The one IPC interface the UI uses. Components get it from `useIpc()`; only
// `createTauriIpc` (tauri.ts) talks to Tauri.

import type {
  AppInfo,
  AudioCheckEvent,
  AudioCheckView,
  AudioPageView,
  AudioSettingsValue,
  CallEndStopView,
  CaptureMode,
  ExportDone,
  HardwareView,
  IpcError,
  JobEvent,
  LinkChoice,
  MeetingDetail,
  MeetingEvent,
  MeetingListView,
  MeetingSnapshot,
  DeleteAsk,
  ModelJobEvent,
  UpdateEvent,
  UpdateView,
  ScheduleChoice,
  ModelSettingsValue,
  ModelSettingsView,
  ModelsView,
  PersonListView,
  PersonRemovedView,
  VoicesForgottenView,
  SavedVoiceResult,
  LinkResult,
  MarkedMeResult,
  MergeResult,
  NotThisPersonResult,
  RemovedView,
  SearchResultsView,
  ClaudeCodeStatusView,
  CodexStatusView,
  SummarySettingsValue,
  SummarySettingsView,
  SummaryFieldRef,
  DictionaryWordAdded,
  GeneralView,
  PreviewsChoice,
  PreviewsView,
  ShellEvent,
  SyncEvent,
  DamagedView,
  DamageEvent,
  RecoveredRecording,
  ObsidianSettingsValue,
  ObsidianSettingsView,
  SpeakerTimingChoice,
  SpeakersView,
  VoiceEvent,
  WindowTheme,
  commands,
} from "./bindings";
import type { BenchmarkCommands, BenchmarkEvent } from "./benchmark";
import type { CudaCommands, CudaEvent } from "./cuda";
import type { FirstRunCommands } from "./firstRun";
import type { FolderCommands } from "./folders";
import type { StorageCommands } from "./storage";
import type { SummaryStyleCommands } from "./summaryStyle";
import type { SummaryVocabularyCommands } from "./summaryVocabulary";
import type { SummaryOrderCommands } from "./summaryOrder";
import type { SyncCommands } from "./sync";

// Every generated type, for the UI to import from here.
export type * from "./bindings";

/** Everything the UI can ask of the app. One method per command in `bindings.ts`. */
export interface IpcCommands
  extends StorageCommands,
    SummaryStyleCommands,
    SummaryVocabularyCommands,
    BenchmarkCommands,
    FirstRunCommands,
    FolderCommands,
    CudaCommands,
    SyncCommands,
    SummaryOrderCommands {
  /** The app version and data directory. */
  appInfo(): Promise<AppInfo>;
  /** The meetings, newest first (T14.64); a damaged row is left out and reported to the damage
   * scans (T14.65). Rejects with an `IpcFailure`. */
  listMeetings(): Promise<MeetingListView>;
  /** The meetings whose title, transcript or summary contains `query`, newest first. An empty
   * query finds nothing. Rejects with an `IpcFailure`. */
  searchMeetings(query: string): Promise<SearchResultsView>;
  /** Starts a meeting and resolves with its id once it records. Rejects with an
   * `IpcFailure` (kind `busy` while another meeting runs, or a pre-flight failure).
   * `keepLocal` keeps its summary on this computer (T12.13; asked only when it starts). */
  startMeeting(mode: CaptureMode, title: string | null, keepLocal: boolean): Promise<string>;
  /** Stops the recording meeting. Rejects with an `IpcFailure` (`not_recording`). */
  stopMeeting(): Promise<void>;
  /** Stops the final pass and the summary of a meeting whose recording is saved; its `Summary`
   * event says how it ended. A meeting still recording or already finished: nothing happens. */
  cancelFinishing(meeting: string): Promise<void>;
  /** "Keep recording" on the offer to stop when a call seems to have ended. */
  keepRecording(): Promise<void>;
  /** What a window that has just loaded needs to show the meetings in progress (T14.51): the
   * meeting the screen follows, recording or finishing, and those finishing behind it. Read after subscribing to `onMeetingEvent`; every event heard meanwhile is
   * then applied on top (`useLiveMeeting`). Rejects with an `IpcFailure`. */
  meetingSnapshot(): Promise<MeetingSnapshot>;
  /** Answers the offer to record a call that seems to have started (T12.86): with `start`, the
   * app starts the meeting itself. Resolves to whether the answer was taken (a closed question
   * takes none). */
  answerCallStart(start: boolean): Promise<boolean>;
  /** Whether a call's recording stops by itself when the call seems to have ended (the General
   * page, T14.52; off by default). */
  callEndStop(): Promise<CallEndStopView>;
  /** Stores it, from the next meeting; resolves with it as stored. */
  setCallEndStop(on: boolean): Promise<CallEndStopView>;
  /** Whether Earshot offers to record when a call starts (the General page; on by default). */
  callStartOffer(): Promise<boolean>;
  /** Stores whether Earshot offers to record when a call starts; resolves with it as stored. */
  setCallStartOffer(on: boolean): Promise<boolean>;
  /** Shows the window as the compact listening card, or the full app. */
  setCompact(compact: boolean): Promise<void>;
  /** Puts the native title bar on a theme, or back on the system's (`null`). */
  setWindowTheme(theme: WindowTheme | null): Promise<void>;
  /** Everything the meeting detail screen shows. Rejects with `meeting_not_found`. */
  getMeeting(meeting: string): Promise<MeetingDetail>;
  /** Gives the meeting a new title ("" makes it untitled). Rejects with `invalid_title`. */
  renameMeeting(meeting: string, title: string): Promise<void>;
  /** Replaces the text of one line of the final transcript; the line keeps its id and times.
   * Resolves with the words the bar under the line offers to add to the Dictionary
   * (T12.15f: words the edit wrote, neither common nor on the word list; nothing is added).
   * Rejects with `invalid_text`, `segment_not_found` or `draft_transcript`. */
  editSegment(meeting: string, segment: string, text: string): Promise<string[]>;
  /** Moves a final line (T12.90) to `speaker`, the id of one of its track's
   * `MeetingDetail.movable_by_track` other than its own speaker, or to a new
   * "Speaker N" when `speaker` is `null`; the line keeps its words and is marked edited. Also
   * gives a line with an unknown speaker (T12.65) one. Rejects with `speaker_not_on_track`,
   * `speaker_not_found`, `segment_not_found` or `draft_transcript`. */
  moveLine(meeting: string, segment: string, speaker: string | null): Promise<void>;
  /** Splits a final line before its white-space token `token` (T12.90; only a
   * `TranscriptRow.splittable` line); resolves with the second line's id. Both parts are marked
   * edited. Rejects with `split_out_of_range`, `split_needs_word_times`, `segment_not_found` or
   * `draft_transcript`. */
  splitLine(meeting: string, segment: string, token: number): Promise<string>;
  /** "Use it", or another word from `MeetingDetail.word_list` (T12.15e): word `token` of a
   * final line becomes `word`, its punctuation kept; the line is marked edited. Rejects with
   * `word_not_listed`, `word_not_found`, `segment_not_found` or `draft_transcript`. */
  useWord(meeting: string, segment: string, token: number, word: string): Promise<void>;
  /** "Put back" (T12.15e): a changed word reads as decoded again. Rejects with
   * `no_word_choice`, `segment_not_found` or `draft_transcript`. */
  putBackWord(meeting: string, segment: string, token: number): Promise<void>;
  /** "Keep" (T12.15e): the suggestion goes and does not come back for this meeting; the
   * line is not changed. Rejects with `word_not_found`, `segment_not_found` or
   * `draft_transcript`. */
  keepWord(meeting: string, segment: string, token: number): Promise<void>;
  /** "Add to Dictionary" on a word of the transcript (T12.15f): the word of `token` (without
   * its punctuation) joins the Dictionary; `added` is false when it was already there (case
   * ignored). Rejects with `invalid_setting` and the Dictionary page's own message. */
  addDictionaryWord(token: string): Promise<DictionaryWordAdded>;
  /** "Remove from Dictionary", and "Undo" after an add (T12.15f): the entry that is `word`
   * (case ignored) goes; false when there is none. */
  removeDictionaryWord(word: string): Promise<boolean>;
  /** Corrects one text of the current summary `summary` (T12.16); the text before the edit
   * becomes the previous summary. Rejects with `invalid_summary_text` or `summary_changed`. */
  editSummary(meeting: string, summary: string, field: SummaryFieldRef, text: string): Promise<void>;
  /** Renames a speaker. Rejects with an edit refusal (`invalid_name`, ...). */
  renameSpeaker(meeting: string, speaker: string, name: string): Promise<void>;
  /** Merges speaker `merge` into `keep`; resolves with the voice samples taken back (T12.77b7). */
  mergeSpeakers(meeting: string, keep: string, merge: string): Promise<MergeResult>;
  /** Links a speaker to a person; resolves with the person's id and the voice samples taken
   * back from the person it was linked to (T12.77b7). */
  linkSpeaker(meeting: string, speaker: string, choice: LinkChoice): Promise<LinkResult>;
  /** "This is me": a voice of an in-room meeting becomes its one "Me" row. Saves no voice.
   * Rejects with `not_in_room` or `meeting_has_me`. Resolves with the separate persons named
   * after the user, whom the panel offers to merge into the user (T12.44), and the voice
   * samples taken back (T12.77b7). */
  markMe(meeting: string, speaker: string): Promise<MarkedMeResult>;
  /** Merges a separate person named after the user into the user (T12.44). Rejects with
   * `person_not_found` or `not_named_after_user`. */
  mergeIntoMe(person: string): Promise<void>;
  /** "This isn't me": a "Me" row of an in-room meeting goes back to an unnamed voice.
   * Rejects with `recognised_me` on a row the user's voiceprint named (T12.44). */
  unmarkMe(meeting: string, speaker: string): Promise<void>;
  /** Renames a person and their speaker rows in every meeting. */
  renamePerson(person: string, name: string): Promise<number>;
  /** Every person, by name (T14.57); a damaged row is left out and reported to the damage
   * scans (T14.65). */
  listPersons(): Promise<PersonListView>;
  /** "Save" on a voice that needs a name (T12.19): names it, links it to that person and
   * remembers the voice, in one step. */
  saveVoice(meeting: string, speaker: string, choice: LinkChoice): Promise<SavedVoiceResult>;
  /** "Ignore": the voice no longer needs a name and keeps its "Speaker N" label, on every
   * computer (T12.93). Rejects with `not_unnamed`. */
  ignoreSpeaker(meeting: string, speaker: string): Promise<void>;
  /** Undoes "Ignore": the voice needs a name again. */
  unignoreSpeaker(meeting: string, speaker: string): Promise<void>;
  /** "Not <name>" on a named voice (T12.77): unlinked from the person, back to "Speaker N" and
   * ignored in this meeting. Rejects with `user_row`, `no_person` or a retryable
   * `meeting_busy`. Resolves with what was taken back of the voice (T12.77b7). */
  notThisPerson(meeting: string, speaker: string): Promise<NotThisPersonResult>;
  /** Forgets every voiceprint of a person; says whether a damaged row was left (T14.57). */
  forgetPersonVoices(person: string): Promise<VoicesForgottenView>;
  /** Removes a person; says whether a damaged row was left (T14.57). Rejects with kind
   * `damaged` while a member's details on this computer are damaged (T14.65). */
  removePerson(person: string): Promise<PersonRemovedView>;
  /** The Updates section's state. */
  updateStatus(): Promise<UpdateView>;
  /** Asks the update host for the latest version; `UpdateEvent`s follow. */
  checkForUpdate(): Promise<void>;
  /** Downloads what the last check found; `UpdateEvent`s follow. */
  downloadUpdate(): Promise<void>;
  /** Stops a download; what arrived is kept. */
  cancelUpdate(): Promise<void>;
  /** Turns automatic checks (at each start and on the schedule) on or off. */
  setUpdateAutoCheck(on: boolean): Promise<UpdateView>;
  /** Stores how often automatic checks run; applies at the schedule's next wake. */
  setUpdateSchedule(schedule: ScheduleChoice): Promise<UpdateView>;
  /** Starts the verified installer and exits. Rejects with `busy` or `update_not_ready`. */
  installUpdate(): Promise<void>;
  /** A speaker's sample as a base64 WAV file; `null` when the audio is no longer kept. */
  speakerSample(meeting: string, speaker: string): Promise<string | null>;
  /** Starts a re-transcription; `JobEvent`s follow. Rejects with `busy` / `meeting_busy`. */
  retranscribe(meeting: string): Promise<void>;
  /** Starts a re-summary; `JobEvent`s follow. Rejects with `busy` / `meeting_busy`. */
  resummarise(meeting: string): Promise<void>;
  /** Cancels the meeting's re-transcription or re-summary (T12.41); its last `JobEvent` follows
   * (`Cancelled`, or what it finished with). No job is not an error. */
  cancelJob(meeting: string): Promise<void>;
  /** Swaps the current summary with the previous one. */
  undoSummary(meeting: string): Promise<void>;
  /** The meeting's detail showed summary `summary` (T12.76): the list stops marking it new.
   * Resolves to whether that changed anything. */
  markSummarySeen(meeting: string, summary: string): Promise<boolean>;
  /** Lets the summary writer summarise a meeting kept on this computer from now on (T12.13).
   * Sends nothing: the next summary does. */
  allowSummaryWriter(meeting: string): Promise<void>;
  /** The recordings Earshot was closed during whose audio start-up recovery saved (T9.18),
   * each returned once: the window says so once. */
  recoveredRecordings(): Promise<RecoveredRecording[]>;
  /** Exports to the Obsidian vault. Rejects with `no_vault` while none is set. */
  exportMeeting(meeting: string): Promise<ExportDone>;
  /** What deleting the meeting means now (T12.38): the delete question follows it. */
  meetingDeletion(meeting: string): Promise<DeleteAsk>;
  /** Deletes the meeting; with `stopFinishing`, a final pass or summary running on it is stopped
   * first. Rejects with `meeting_finishing` (without it), `meeting_recording`, `meeting_job`,
   * `meeting_needs_restart`, `meeting_stopping` (the stopped work has not let go yet) or
   * `meeting_busy`. */
  /** `stuck`: the user answered a T10.8t question (`StuckRemoved`, `StuckNotSeen`, `StuckSyncOff`)
   * with "Delete"; without it such a meeting is refused, never deleted on every device. */
  deleteMeeting(meeting: string, stopFinishing?: boolean, stuck?: boolean): Promise<void>;
  /** This computer's hardware as read and the parts this build runs models on. */
  hardware(): Promise<HardwareView>;
  /** The Models page: every model, the choices, the recommendations, the check, what is used. */
  models(): Promise<ModelsView>;
  /** The Models page settings. */
  modelSettings(): Promise<ModelSettingsView>;
  /** Stores the Models page settings. Rejects with `invalid_setting` (nothing stored). */
  setModelSettings(settings: ModelSettingsValue): Promise<ModelSettingsView>;
  /** Starts downloading a model; `ModelJobEvent`s follow. Rejects with `busy`, `unknown_model`. */
  startDownload(model: string): Promise<void>;
  /** Cancels a download (what arrived is kept). Rejects with `not_downloading`. */
  cancelDownload(model: string): Promise<void>;
  /** Removes a model's files. Rejects with `model_in_use` for a chosen or kept model. */
  removeModel(model: string): Promise<RemovedView>;
  /** Starts the model check in its own process; `ModelJobEvent`s follow. Rejects with
   * `busy` while a check, a meeting or a meeting job runs. */
  runCheck(): Promise<void>;
  /** Cancels the running model check (a `Failed` follows). Rejects with `not_checking`. */
  cancelCheck(): Promise<void>;
  /** The Summaries page settings. */
  summarySettings(): Promise<SummarySettingsView>;
  /** Stores the Summaries page settings. Rejects with `invalid_setting` (nothing stored). */
  setSummarySettings(settings: SummarySettingsValue): Promise<SummarySettingsView>;
  /** Stores the Anthropic API key in Windows Credential Manager; it is never sent back.
   * Rejects with `invalid_setting` (not a key) or `api_key` (Credential Manager failed). */
  setApiKey(key: string): Promise<void>;
  /** Whether an Anthropic API key is stored. Rejects with `api_key`. */
  hasApiKey(): Promise<boolean>;
  /** Removes the stored Anthropic API key. Rejects with `api_key`. */
  removeApiKey(): Promise<void>;
  /** Whether Claude Code is installed and signed in, with how to fix it (T7.4ga). */
  claudeCodeStatus(): Promise<ClaudeCodeStatusView>;
  /** Whether Codex is installed and signed in, with how to fix it (T7.4gc). */
  codexStatus(): Promise<CodexStatusView>;
  /** The Speakers page: when speaker detection runs and whether your voice is saved. */
  speakers(): Promise<SpeakersView>;
  /** Stores when speaker detection runs (from the next meeting). Rejects with
   * `invalid_setting` for the battery choice on a computer without a battery. */
  setSpeakerTiming(timing: SpeakerTimingChoice): Promise<SpeakersView>;
  /** Stores the user's name; empty goes back to none. Refuses an unusable name. */
  setMyName(name: string): Promise<SpeakersView>;
  /** Records a voice sample and saves it as your voiceprint (ask the user first);
   * `VoiceEvent`s follow. Rejects with `busy` while a sample, a meeting or the check runs. */
  startVoiceSample(): Promise<void>;
  /** Cancels the voice sample; nothing is saved. */
  cancelVoiceSample(): Promise<void>;
  /** Forgets your voice; resolves with how many voiceprints were forgotten, and whether a
   * damaged row was left or not all of it may have been reached (T14.57). */
  forgetMyVoice(): Promise<VoicesForgottenView>;
  /** The Obsidian page settings. */
  obsidianSettings(): Promise<ObsidianSettingsView>;
  /** Checks and stores the Obsidian page settings. Rejects with `invalid_setting`. */
  setObsidianSettings(settings: ObsidianSettingsValue): Promise<ObsidianSettingsView>;
  /** Opens the Windows folder dialog, starting at `start`; resolves with the folder chosen or
   * null when cancelled. Stores nothing. Rejects with `folder_dialog` when it cannot open. */
  pickObsidianVault(start: string): Promise<string | null>;
  /** The General page: start with Windows, the theme, the version. */
  generalSettings(): Promise<GeneralView>;
  /** Turns "start Earshot with Windows" on or off. Rejects with `autostart`. */
  setStartWithWindows(on: boolean): Promise<GeneralView>;
  /** Whether meetings show provisional words on this computer (T9.1mb). */
  previewsSettings(): Promise<PreviewsView>;
  /** Stores whose provisional words meetings show (T9.14), from the next meeting. */
  setPreviews(choice: PreviewsChoice): Promise<PreviewsView>;
  /** Where the crash logs are (T9.1e), null when the app has no data folder. */
  crashLogsFolder(): Promise<string | null>;
  /** Quits the app: a recording meeting is stopped and finalised first. */
  quitApp(): Promise<void>;
  /** The Audio page: its settings and the devices Windows lists now (T7.4i). */
  audioSettings(): Promise<AudioPageView>;
  /** Stores the Audio page settings. Rejects with `invalid_setting` (nothing stored). */
  setAudioSettings(settings: AudioSettingsValue): Promise<AudioPageView>;
  /** The stored capture mode a new meeting starts with (reads no devices). */
  defaultCaptureMode(): Promise<CaptureMode>;
  /** The last audio check of the microphone and output a meeting would use now (T7.4j). */
  audioCheck(): Promise<AudioCheckView>;
  /** Starts the audio check: it plays short sounds through the output (warn the user
   * first); `AudioCheckEvent`s follow. Rejects with `busy` while a check, a meeting, the
   * model check or the voice sample runs. */
  startAudioCheck(): Promise<void>;
  /** Cancels the audio check; nothing is stored. */
  cancelAudioCheck(): Promise<void>;
  /** Details of the damaged-items banner (T14.65): runs a scan and returns counts by kind,
   * the switched-off kinds and where a Repair is. Counts only. */
  damagedItems(): Promise<DamagedView>;
  /** Repair from sync: reads everything from the sync server again; removes nothing.
   * Rejects with `invalid` while sync is off, `busy` while a Repair runs. */
  repairFromSync(): Promise<void>;
  /** Whether the damaged-items banner shows (the stored record; no scan). */
  damageBanner(): Promise<boolean>;
  /** Dismisses the banner until a scan finds more damaged items in any kind. */
  dismissDamageBanner(): Promise<void>;
}

/** The commands plus the app's events. */
export interface Ipc extends IpcCommands {
  /** Calls `handler` for every meeting event; resolves with a function that stops it. */
  onMeetingEvent(handler: (event: MeetingEvent) => void): Promise<() => void>;
  /** Calls `handler` for every job event (re-transcribe, re-summarise). */
  onJobEvent(handler: (event: JobEvent) => void): Promise<() => void>;
  /** Calls `handler` for every model job event (downloads, the model check). */
  onModelJobEvent(handler: (event: ModelJobEvent) => void): Promise<() => void>;
  /** Where an update stands, as it changes. */
  onUpdateEvent(handler: (event: UpdateEvent) => void): Promise<() => void>;
  /** Calls `handler` for every voice sample event. */
  onVoiceEvent(handler: (event: VoiceEvent) => void): Promise<() => void>;
  /** Calls `handler` for every audio check event. */
  onAudioCheckEvent(handler: (event: AudioCheckEvent) => void): Promise<() => void>;
  /** Calls `handler` for every benchmark event. */
  onBenchmarkEvent(handler: (event: BenchmarkEvent) => void): Promise<() => void>;
  /** Calls `handler` for every CUDA download event. */
  onCudaEvent(handler: (event: CudaEvent) => void): Promise<() => void>;
  /** Calls `handler` for what the tray, the shortcut and notifications ask of the window. */
  onShellEvent(handler: (event: ShellEvent) => void): Promise<() => void>;
  /** Calls `handler` after every sync tick that changed rows here (T12.81): the meetings it
   * touched, by id only. */
  onSyncEvent(handler: (event: SyncEvent) => void): Promise<() => void>;
  /** Calls `handler` after every damage scan and Repair step (T14.65): whether the banner
   * shows and where a Repair is. */
  onDamageEvent(handler: (event: DamageEvent) => void): Promise<() => void>;
}

/** The names of the generated commands; `IpcCommands` must have exactly these methods. */
export type CommandName = keyof typeof commands;

/** The event subscriptions of `Ipc` (not commands). */
export const EVENT_METHODS = [
  "onMeetingEvent",
  "onJobEvent",
  "onModelJobEvent",
  "onUpdateEvent",
  "onVoiceEvent",
  "onAudioCheckEvent",
  "onBenchmarkEvent",
  "onCudaEvent",
  "onShellEvent",
  "onSyncEvent",
  "onDamageEvent",
] as const;

// Compile-time check: a command added in Rust without an `Ipc` method (or the reverse)
// fails `tsc`.
type Missing =
  | Exclude<CommandName, keyof IpcCommands>
  | Exclude<keyof IpcCommands, CommandName>
  | Exclude<keyof Ipc, CommandName | (typeof EVENT_METHODS)[number]>;
export const everyCommandIsInIpc: [Missing] extends [never] ? true : never = true;

/** The error kind every command fails with when the database was saved by a newer Earshot
 * (`ipc::NEWER_DATA_KIND` in Rust): the app shows its own screen for it. */
export const NEWER_DATA_KIND = "newer_data";

/** Why "This isn't me" is refused on a "Me" row the user's voiceprint named (T12.44): the
 * refusal and the Speakers panel's tooltip (`detail::RECOGNISED_ME_COPY`, same text). */
export const RECOGNISED_ME_COPY =
  'Earshot recognised your voice here from your voiceprint. To change this, forget your voice in Settings, People, then choose "This isn\'t me".';

/** Why a line cannot be split (T12.90): the runtime's refusal and the text under the line
 * menu's disabled "Split line" (`detail::SPLIT_NEEDS_WORD_TIMES_COPY`, same text, pinned by a
 * detail test). */
export const SPLIT_NEEDS_WORD_TIMES_COPY =
  "This line was edited, so Earshot no longer knows where its words fall. Split it before editing its words.";

/** A move refused because the speaker no longer belongs to the line's track (T12.90;
 * `detail::SPEAKER_NOT_ON_TRACK_COPY`, same text, pinned by a detail test). */
export const SPEAKER_NOT_ON_TRACK_COPY = "That speaker is no longer on this side of the meeting. Open the menu again.";

/** A split position outside the line (T12.90; `detail::SPLIT_OUT_OF_RANGE_COPY`, same text,
 * pinned by a detail test). */
export const SPLIT_OUT_OF_RANGE_COPY = "Choose a word inside the line to split before.";

/** The error kind every command fails with when the data folder could not be opened at the
 * start (`ipc::DATA_FOLDER_KIND` in Rust, T9.23): the app shows its own screen, whose Try
 * again restarts Earshot. */
export const DATA_FOLDER_KIND = "data_folder";

/** The error kind of a saved API key that cannot be read (`summaries::KEY_UNREADABLE_KIND` in
 * Rust, T10.10c): the Summaries page offers Remove key for it, and not for a Credential Manager
 * failure, where removing cannot work either. */
export const KEY_UNREADABLE_KIND = "api_key_unreadable";

/** A failed IPC call: carries the app's `IpcError`. */
export class IpcFailure extends Error {
  readonly error: IpcError;

  constructor(error: IpcError) {
    super(error.message);
    this.name = "IpcFailure";
    this.error = error;
  }
}

/** The text of a failed IPC call (or any thrown value). */
export function errorText(e: unknown): string {
  if (e instanceof IpcFailure) return e.error.message;
  if (e instanceof Error) return e.message;
  return String(e);
}
