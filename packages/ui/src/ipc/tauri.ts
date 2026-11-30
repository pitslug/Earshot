// The Tauri implementation of `Ipc`: the only module that calls the generated bindings
// (and through them `@tauri-apps/api`).

import { onBackButtonPress } from "@tauri-apps/api/app";
import { invoke } from "@tauri-apps/api/core";

import { commands, events } from "./bindings";
import { type Ipc, type IpcError, IpcFailure } from "./ipc";
import { type PhoneAppIpc, phoneIpc } from "./phone";

type Result<T> = { status: "ok"; data: T } | { status: "error"; error: IpcError };

function unwrap<T>(result: Result<T>): T {
  if (result.status === "error") throw new IpcFailure(result.error);
  return result.data;
}

/** True when the page runs inside the Tauri webview. */
export function isTauri(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

/** What a phone-only command's refusal becomes when it is not the phone's error shape. */
export const PHONE_COMMAND_FAILED: IpcError = {
  kind: "internal",
  message: "Earshot could not do that. Try again.",
  retryable: false,
};

/** A phone-only command's refusal (T10.5bc): an `Error` is passed on as it is, the phone's
 * error (`kind`, `message`, `retryable`) becomes an `IpcFailure`, and anything else becomes
 * `PHONE_COMMAND_FAILED`, so no refusal ever reads as an empty message. */
export function phoneRefusal(e: unknown): Error {
  if (e instanceof Error) return e;
  if (typeof e === "object" && e !== null) {
    const { kind, message, retryable } = e as Record<string, unknown>;
    if (typeof kind === "string" && typeof message === "string" && message !== "" && typeof retryable === "boolean") {
      return new IpcFailure({ kind, message, retryable });
    }
  }
  return new IpcFailure(PHONE_COMMAND_FAILED);
}

/** A phone-only command (T10.5bc), which the desktop's generated bindings do not hold. */
async function phoneCommand<T>(name: string, args?: Record<string, unknown>): Promise<T> {
  try {
    // Commands without arguments are invoked with none, as before (T10.5bc).
    return await (args === undefined ? invoke<T>(name) : invoke<T>(name, args));
  } catch (e) {
    throw phoneRefusal(e);
  }
}

/** `Ipc` over the commands `earshot-android` registers (T10.2b2): everything else is refused
 * by `phoneIpc` without reaching Rust. */
export function createAndroidIpc(): PhoneAppIpc {
  return phoneIpc({
    listMeetings: async () => unwrap(await commands.listMeetings()),
    getMeeting: async (meeting) => unwrap(await commands.getMeeting(meeting)),
    appInfo: () => commands.appInfo(),
    // The Speakers tab (T10.2c).
    listPersons: async () => unwrap(await commands.listPersons()),
    linkSpeaker: async (meeting, speaker, choice) => unwrap(await commands.linkSpeaker(meeting, speaker, choice)),
    saveVoice: async (meeting, speaker, choice) => unwrap(await commands.saveVoice(meeting, speaker, choice)),
    ignoreSpeaker: async (meeting, speaker) => {
      unwrap(await commands.ignoreSpeaker(meeting, speaker));
    },
    unignoreSpeaker: async (meeting, speaker) => {
      unwrap(await commands.unignoreSpeaker(meeting, speaker));
    },
    notThisPerson: async (meeting, speaker) => unwrap(await commands.notThisPerson(meeting, speaker)),
    speakerSample: async (meeting, speaker) => unwrap(await commands.speakerSample(meeting, speaker)),
    // Pairing and the Sync section (T10.8d).
    syncView: async () => unwrap(await commands.syncView()),
    syncDevices: async () => unwrap(await commands.syncDevices()),
    joinSync: async (address, code) => unwrap(await commands.joinSync(address, code)),
    setSyncVoiceprints: async (on) => unwrap(await commands.setSyncVoiceprints(on)),
    setSyncDictionary: async (on) => unwrap(await commands.setSyncDictionary(on)),
    // This phone's name (T10.8q): the desktop's command, same argument.
    setSyncDeviceName: async (name) => unwrap(await commands.setSyncDeviceName(name)),
    removeSyncDevice: async () => unwrap(await commands.removeSyncDevice()),
    // What a sync tick brought, by id (T10.8e).
    onSyncEvent: (handler) => events.syncEvent.listen((event) => handler(event.payload)),
    // Damaged items (T10.8e2b): the desktop's commands and event.
    onDamageEvent: (handler) => events.damageEvent.listen((event) => handler(event.payload)),
    damagedItems: async () => unwrap(await commands.damagedItems()),
    repairFromSync: async () => {
      unwrap(await commands.repairFromSync());
    },
    damageBanner: async () => unwrap(await commands.damageBanner()),
    dismissDamageBanner: async () => {
      unwrap(await commands.dismissDamageBanner());
    },
    // The waiting banner's Stop (T10.9b).
    stopWaitingSummary: async (meeting) => unwrap(await commands.stopWaitingSummary(meeting)),
  }, {
    // The Obsidian vault folder (T10.5bc).
    phoneVault: () => phoneCommand("phone_vault"),
    choosePhoneVault: () => phoneCommand("choose_phone_vault"),
    clearPhoneVault: () => phoneCommand("clear_phone_vault"),
    // Export (T10.5c).
    exportPhoneMeeting: (meeting) => phoneCommand("export_phone_meeting", { meeting }),
  }, {
    // The recording screen (T10.4h).
    startPhoneRecording: () => phoneCommand("start_phone_recording"),
    stopPhoneRecording: () => phoneCommand("stop_phone_recording"),
    phoneRecording: () => phoneCommand("phone_recording"),
    phoneRecordingNoteSeen: (id) => phoneCommand("phone_recording_note_seen", { id }),
  }, {
    // The third-party notices the APK carries (T10.6d).
    about: { thirdPartyNotices: () => phoneCommand("third_party_notices") },
    // The models page (T10.4g).
    models: {
      phoneModels: () => phoneCommand("phone_models"),
      downloadPhoneModel: (model) => phoneCommand("download_phone_model", { model }),
      stopPhoneModelDownload: (model) => phoneCommand("stop_phone_model_download", { model }),
      removePhoneModel: (model) => phoneCommand("remove_phone_model", { model }),
    },
    // Finishing a meeting (T10.4m).
    finish: {
      finishPhoneMeeting: (meeting) => phoneCommand("finish_phone_meeting", { meeting }),
      phoneMeetingFinish: (meeting) => phoneCommand("phone_meeting_finish", { meeting }),
    },
    // The recovery notice (T10.4n).
    recovery: {
      phoneRecoveredRecordings: () => phoneCommand("phone_recovered_recordings"),
      phoneRecoveredSeen: (meeting) => phoneCommand("phone_recovered_seen", { meeting }),
    },
    // The Summaries section (T10.9b).
    summaries: {
      phoneSummaries: (computers) => phoneCommand("phone_summaries", { computers }),
      setPhoneSummaryOrder: (steps, endpoint) => phoneCommand("set_phone_summary_order", { steps, endpoint }),
      pickPhoneService: (service) => phoneCommand("pick_phone_service", { service }),
      setPhoneApiKey: (key) => phoneCommand("set_phone_api_key", { key }),
      removePhoneApiKey: () => phoneCommand("remove_phone_api_key"),
    },
  });
}

/** The Android hardware or gesture Back (T10.2d): Tauri's `onBackButtonPress` (2.9+, plugin
 * `app` event `back-button`, allowed by `core:default`). While any listener is registered
 * Android no longer goes back or leaves the app on its own, so the phone registers one only
 * while it has something to close; `stop` unregisters it, also when it is called before the
 * registration has finished.
 *
 * Tauri keeps the listeners natively, by channel, in `Plugin.listeners`, across a reload of the
 * page (tauri 2.12.4 `mobile/android/.../plugin/Plugin.kt`: `removeListener` needs the channel
 * id and nothing clears the list, so a new page cannot find or remove an old page's channel). A
 * page that goes away with a listener still registered would leave every Back sent to a dead
 * channel until the process ends, so the listener is also released on `pagehide`.
 *
 * A refused `remove_listener` leaves the channel registered, so Android's own Back stays off:
 * a later press then reaches this handler, which does not act on it but asks Tauri to remove
 * the channel again. The trap lasts until a retry is accepted or the app restarts; it is never
 * an unhandled rejection. */
export function androidBackButton(onBack: () => void): () => void {
  let stopped = false;
  const listener = onBackButtonPress(() => {
    if (stopped) release();
    else onBack();
  });
  // A refused registration leaves Android's own Back in place: nothing to report.
  listener.catch(() => {});
  function release() {
    listener.then(
      (l) => l.unregister().catch(() => {}),
      () => {},
    );
  }
  const stop = () => {
    if (stopped) return;
    stopped = true;
    window.removeEventListener("pagehide", stop);
    release();
  };
  window.addEventListener("pagehide", stop);
  return stop;
}
/** `Ipc` over the app's Rust commands and events. */
export function createTauriIpc(): Ipc {
  // Numbers the searches in the order they are sent, so Rust never lets an older one replace a
  // newer one that began first; the page number tells this page's searches from those of the
  // page before a reload, which counted from 1 too.
  const searchPage = crypto.getRandomValues(new Uint32Array(1))[0];
  let searchesSent = 0;
  return {
    appInfo: () => commands.appInfo(),
    listMeetings: async () => unwrap(await commands.listMeetings()),
    searchMeetings: async (query) => {
      searchesSent += 1;
      return unwrap(await commands.searchMeetings(query, searchPage, searchesSent));
    },
    startMeeting: async (mode, title, keepLocal) =>
      unwrap(await commands.startMeeting(mode, title, keepLocal)),
    stopMeeting: async () => {
      unwrap(await commands.stopMeeting());
    },
    cancelFinishing: async (meeting) => {
      await commands.cancelFinishing(meeting);
    },
    keepRecording: async () => {
      await commands.keepRecording();
    },
    meetingSnapshot: async () => unwrap(await commands.meetingSnapshot()),
    answerCallStart: (start) => commands.answerCallStart(start),
    callEndStop: async () => unwrap(await commands.callEndStop()),
    setCallEndStop: async (on) => unwrap(await commands.setCallEndStop(on)),
    callStartOffer: async () => unwrap(await commands.callStartOffer()),
    setCallStartOffer: async (on) => unwrap(await commands.setCallStartOffer(on)),
    setCompact: async (compact) => {
      unwrap(await commands.setCompact(compact));
    },
    setWindowTheme: async (theme) => {
      unwrap(await commands.setWindowTheme(theme));
    },
    getMeeting: async (meeting) => unwrap(await commands.getMeeting(meeting)),
    renameMeeting: async (meeting, title) => {
      unwrap(await commands.renameMeeting(meeting, title));
    },
    editSegment: async (meeting, segment, text) => unwrap(await commands.editSegment(meeting, segment, text)),
    moveLine: async (meeting, segment, speaker) => {
      unwrap(await commands.moveLine(meeting, segment, speaker));
    },
    splitLine: async (meeting, segment, token) => unwrap(await commands.splitLine(meeting, segment, token)),
    useWord: async (meeting, segment, token, word) => {
      unwrap(await commands.useWord(meeting, segment, token, word));
    },
    putBackWord: async (meeting, segment, token) => {
      unwrap(await commands.putBackWord(meeting, segment, token));
    },
    keepWord: async (meeting, segment, token) => {
      unwrap(await commands.keepWord(meeting, segment, token));
    },
    addDictionaryWord: async (token) => unwrap(await commands.addDictionaryWord(token)),
    removeDictionaryWord: async (word) => unwrap(await commands.removeDictionaryWord(word)),
    editSummary: async (meeting, summary, field, text) => {
      unwrap(await commands.editSummary(meeting, summary, field, text));
    },
    renameSpeaker: async (meeting, speaker, name) => {
      unwrap(await commands.renameSpeaker(meeting, speaker, name));
    },
    mergeSpeakers: async (meeting, keep, merge) => unwrap(await commands.mergeSpeakers(meeting, keep, merge)),
    linkSpeaker: async (meeting, speaker, choice) =>
      unwrap(await commands.linkSpeaker(meeting, speaker, choice)),
    markMe: async (meeting, speaker) => unwrap(await commands.markMe(meeting, speaker)),
    mergeIntoMe: async (person) => {
      unwrap(await commands.mergeIntoMe(person));
    },
    unmarkMe: async (meeting, speaker) => {
      unwrap(await commands.unmarkMe(meeting, speaker));
    },
    renamePerson: async (person, name) => unwrap(await commands.renamePerson(person, name)),
    listPersons: async () => unwrap(await commands.listPersons()),
    saveVoice: async (meeting, speaker, choice) =>
      unwrap(await commands.saveVoice(meeting, speaker, choice)),
    ignoreSpeaker: async (meeting, speaker) => {
      unwrap(await commands.ignoreSpeaker(meeting, speaker));
    },
    unignoreSpeaker: async (meeting, speaker) => {
      unwrap(await commands.unignoreSpeaker(meeting, speaker));
    },
    notThisPerson: async (meeting, speaker) => unwrap(await commands.notThisPerson(meeting, speaker)),
    forgetPersonVoices: async (person) => unwrap(await commands.forgetPersonVoices(person)),
    removePerson: async (person) => unwrap(await commands.removePerson(person)),
    speakerSample: async (meeting, speaker) =>
      unwrap(await commands.speakerSample(meeting, speaker)),
    retranscribe: async (meeting) => {
      unwrap(await commands.retranscribe(meeting));
    },
    resummarise: async (meeting) => {
      unwrap(await commands.resummarise(meeting));
    },
    cancelJob: async (meeting) => {
      unwrap(await commands.cancelJob(meeting));
    },
    allowSummaryWriter: async (meeting) => {
      unwrap(await commands.allowSummaryWriter(meeting));
    },
    recoveredRecordings: async () => unwrap(await commands.recoveredRecordings()),
    undoSummary: async (meeting) => {
      unwrap(await commands.undoSummary(meeting));
    },
    markSummarySeen: async (meeting, summary) => unwrap(await commands.markSummarySeen(meeting, summary)),
    exportMeeting: async (meeting) => unwrap(await commands.exportMeeting(meeting)),
    meetingDeletion: async (meeting) => unwrap(await commands.meetingDeletion(meeting)),
    deleteMeeting: async (meeting, stopFinishing, stuck) => {
      unwrap(await commands.deleteMeeting(meeting, stopFinishing ?? false, stuck ?? false));
    },
    listFolders: async () => unwrap(await commands.listFolders()),
    createFolder: async (name) => unwrap(await commands.createFolder(name)),
    renameFolder: async (folder, name) => {
      unwrap(await commands.renameFolder(folder, name));
    },
    moveToFolder: async (meeting, folder) => {
      unwrap(await commands.moveToFolder(meeting, folder));
    },
    deleteFolderKeepingMeetings: async (folder) =>
      unwrap(await commands.deleteFolderKeepingMeetings(folder)),
    deleteFolderWithMeetings: async (folder) => unwrap(await commands.deleteFolderWithMeetings(folder)),
    hardware: async () => unwrap(await commands.hardware()),
    models: async () => unwrap(await commands.models()),
    modelSettings: async () => unwrap(await commands.modelSettings()),
    setModelSettings: async (settings) => unwrap(await commands.setModelSettings(settings)),
    startDownload: async (model) => {
      unwrap(await commands.startDownload(model));
    },
    cancelDownload: async (model) => {
      unwrap(await commands.cancelDownload(model));
    },
    removeModel: async (model) => unwrap(await commands.removeModel(model)),
    runCheck: async () => {
      unwrap(await commands.runCheck());
    },
    cancelCheck: async () => {
      unwrap(await commands.cancelCheck());
    },
    summarySettings: async () => unwrap(await commands.summarySettings()),
    setSummarySettings: async (settings) => unwrap(await commands.setSummarySettings(settings)),
    setApiKey: async (key) => {
      unwrap(await commands.setApiKey(key));
    },
    hasApiKey: async () => unwrap(await commands.hasApiKey()),
    claudeCodeStatus: async () => unwrap(await commands.claudeCodeStatus()),
    codexStatus: async () => unwrap(await commands.codexStatus()),
    storageSettings: async () => unwrap(await commands.storageSettings()),
    previewRetention: async (retention) => unwrap(await commands.previewRetention(retention)),
    setStorageSettings: async (retention) => unwrap(await commands.setStorageSettings(retention)),
    firstRunState: async () => unwrap(await commands.firstRunState()),
    finishFirstRun: async () => unwrap(await commands.finishFirstRun()),
    summaryStyle: async () => unwrap(await commands.summaryStyle()),
    setSummaryStyle: async (style) => unwrap(await commands.setSummaryStyle(style)),
    setSummaryTemplate: async (template) => unwrap(await commands.setSummaryTemplate(template)),
    summaryVocabulary: async () => unwrap(await commands.summaryVocabulary()),
    addSummaryVocabularyWord: async (text) => unwrap(await commands.addSummaryVocabularyWord(text)),
    removeSummaryVocabularyWord: async (word) => unwrap(await commands.removeSummaryVocabularyWord(word)),
    syncView: async () => unwrap(await commands.syncView()),
    syncDevices: async () => unwrap(await commands.syncDevices()),
    setUpSync: async (address, setupSecret) => unwrap(await commands.setUpSync(address, setupSecret)),
    offerSyncCode: async () => unwrap(await commands.offerSyncCode()),
    joinSync: async (address, code) => unwrap(await commands.joinSync(address, code)),
    setSyncOn: async (on) => unwrap(await commands.setSyncOn(on)),
    setSyncVoiceprints: async (on) => unwrap(await commands.setSyncVoiceprints(on)),
    setSyncDictionary: async (on) => unwrap(await commands.setSyncDictionary(on)),
    syncNow: async () => unwrap(await commands.syncNow()),
    removeSyncDevice: async () => unwrap(await commands.removeSyncDevice()),
    removeOtherSyncDevice: async (id) => unwrap(await commands.removeOtherSyncDevice(id)),
    setSyncOfferSummaries: async (on) => unwrap(await commands.setSyncOfferSummaries(on)),
    setSyncDeviceName: async (name) => unwrap(await commands.setSyncDeviceName(name)),
    summaryHelpers: async () => unwrap(await commands.summaryHelpers()),
    setSummaryHelper: async (device) => unwrap(await commands.setSummaryHelper(device)),
    askSummaryHelper: async (meeting, device) => unwrap(await commands.askSummaryHelper(meeting, device)),
    stopWaitingSummary: async (meeting) => unwrap(await commands.stopWaitingSummary(meeting)),
    summaryOrder: async () => unwrap(await commands.summaryOrder()),
    setSummaryOrder: async (steps, settings) => unwrap(await commands.setSummaryOrder(steps, settings)),
    setOnlineService: async (service) => unwrap(await commands.setOnlineService(service)),
    resummariseWriters: async (meeting) => unwrap(await commands.resummariseWriters(meeting)),
    resummariseWith: async (meeting, step) => {
      unwrap(await commands.resummariseWith(meeting, step));
    },
    audioSettings: async () => unwrap(await commands.audioSettings()),
    setAudioSettings: async (settings) => unwrap(await commands.setAudioSettings(settings)),
    defaultCaptureMode: async () => unwrap(await commands.defaultCaptureMode()),
    audioCheck: async () => unwrap(await commands.audioCheck()),
    startAudioCheck: async () => {
      unwrap(await commands.startAudioCheck());
    },
    cancelAudioCheck: async () => {
      await commands.cancelAudioCheck();
    },
    benchmark: async () => unwrap(await commands.benchmark()),
    startBenchmark: async () => {
      unwrap(await commands.startBenchmark());
    },
    cancelBenchmark: async () => {
      await commands.cancelBenchmark();
    },
    removeApiKey: async () => {
      unwrap(await commands.removeApiKey());
    },
    speakers: async () => unwrap(await commands.speakers()),
    setSpeakerTiming: async (timing) => unwrap(await commands.setSpeakerTiming(timing)),
    setMyName: async (name) => unwrap(await commands.setMyName(name)),
    startVoiceSample: async () => {
      unwrap(await commands.startVoiceSample());
    },
    cancelVoiceSample: async () => {
      await commands.cancelVoiceSample();
    },
    forgetMyVoice: async () => unwrap(await commands.forgetMyVoice()),
    obsidianSettings: async () => unwrap(await commands.obsidianSettings()),
    setObsidianSettings: async (settings) => unwrap(await commands.setObsidianSettings(settings)),
    pickObsidianVault: async (start) => unwrap(await commands.pickObsidianVault(start)),
    generalSettings: async () => unwrap(await commands.generalSettings()),
    setStartWithWindows: async (on) => unwrap(await commands.setStartWithWindows(on)),
    previewsSettings: async () => unwrap(await commands.previewsSettings()),
    setPreviews: async (choice) => unwrap(await commands.setPreviews(choice)),
    crashLogsFolder: () => commands.crashLogsFolder(),
    onVoiceEvent: (handler) => events.voiceEvent.listen((event) => handler(event.payload)),
    onAudioCheckEvent: (handler) => events.audioCheckEvent.listen((event) => handler(event.payload)),
    onBenchmarkEvent: (handler) => events.benchmarkEvent.listen((event) => handler(event.payload)),
    onShellEvent: (handler) => events.shellEvent.listen((event) => handler(event.payload)),
    onSyncEvent: (handler) => events.syncEvent.listen((event) => handler(event.payload)),
    onDamageEvent: (handler) => events.damageEvent.listen((event) => handler(event.payload)),
    damagedItems: async () => unwrap(await commands.damagedItems()),
    repairFromSync: async () => {
      unwrap(await commands.repairFromSync());
    },
    damageBanner: async () => unwrap(await commands.damageBanner()),
    dismissDamageBanner: async () => {
      unwrap(await commands.dismissDamageBanner());
    },
    onUpdateEvent: (handler) => events.updateEvent.listen((event) => handler(event.payload)),
    updateStatus: async () => unwrap(await commands.updateStatus()),
    checkForUpdate: async () => {
      unwrap(await commands.checkForUpdate());
    },
    downloadUpdate: async () => {
      unwrap(await commands.downloadUpdate());
    },
    cancelUpdate: async () => {
      unwrap(await commands.cancelUpdate());
    },
    setUpdateAutoCheck: async (on) => unwrap(await commands.setUpdateAutoCheck(on)),
    setUpdateSchedule: async (schedule) => unwrap(await commands.setUpdateSchedule(schedule)),
    installUpdate: async () => {
      unwrap(await commands.installUpdate());
    },
    cudaSettings: async () => unwrap(await commands.cudaSettings()),
    setCudaSettings: async (value) => unwrap(await commands.setCudaSettings(value)),
    startCudaDownload: async (part, acceptedTerms) => {
      unwrap(await commands.startCudaDownload(part, acceptedTerms));
    },
    cancelCudaDownload: async (part) => {
      unwrap(await commands.cancelCudaDownload(part));
    },
    removeCudaPart: async (part) => unwrap(await commands.removeCudaPart(part)),
    openCudaTerms: async (terms) => {
      unwrap(await commands.openCudaTerms(terms));
    },
    restartApp: async () => {
      unwrap(await commands.restartApp());
    },
    onCudaEvent: (handler) => events.cudaEvent.listen((event) => handler(event.payload)),
    quitApp: async () => {
      unwrap(await commands.quitApp());
    },
    onJobEvent: (handler) => events.jobEvent.listen((event) => handler(event.payload)),
    onModelJobEvent: (handler) =>
      events.modelJobEvent.listen((event) => handler(event.payload)),
    onMeetingEvent: (handler) =>
      events.meetingEvent.listen((event) => handler(event.payload)),
  };
}
