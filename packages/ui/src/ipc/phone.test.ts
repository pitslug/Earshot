// The phone's `Ipc` (T10.2b2): only the commands `earshot-android` registers reach anything;
// every other command is refused with fixed copy and every event but what sync brought (T10.8e)
// subscribes to nothing.
import { describe, expect, it, vi } from "vitest";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(async () => ({ meetings: [] })) }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock("@tauri-apps/api/app", () => ({ onBackButtonPress: vi.fn() }));

import { onBackButtonPress } from "@tauri-apps/api/app";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

import { commands } from "./bindings";
import { EVENT_METHODS, type Ipc, IpcFailure } from "./ipc";
import { createMockIpc, sampleMeetings } from "./mock";
import { createMockPhoneVault, mockNotePath } from "./mockPhoneVault";
import { createMockPhoneRecorder } from "./mockPhoneRecorder";
import {
  MOCK_NOT_OFFERED,
  MOCK_PHONE_MODELS,
  MOCK_REMOVE_WHILE_DOWNLOADING,
  createMockPhoneModels,
  mockToDownload,
} from "./mockPhoneModels";
import { MOCK_NOTICES, createMockPhoneAbout } from "./mockPhoneAbout";
import { MOCK_FINISH_MS, createMockPhoneFinish } from "./mockPhoneFinish";
import { createMockPhoneRecovery } from "./mockPhoneRecovery";
import { createMockPhoneSummaries } from "./mockPhoneSummaries";
import {
  NO_ABOUT,
  NOT_ON_PHONE,
  NO_PHONE_FINISH,
  PHONE_COMMANDS,
  PHONE_EVENTS,
  PHONE_FINISH_COMMANDS,
  PHONE_RECOVERY_COMMANDS,
  PHONE_MODEL_COMMANDS,
  PHONE_ONLY_COMMANDS,
  PHONE_RECORDING_COMMANDS,
  PHONE_SUMMARY_COMMANDS,
  PHONE_SYNC_COMMANDS,
  phoneIpc,
} from "./phone";
import { MOCK_SYNC_CODE } from "./mockSync";
import { androidBackButton, createAndroidIpc } from "./tauri";
import { recordingIpc } from "../test/recordingIpc";
import androidLib from "../../../../apps/android/src-tauri/src/lib.rs?raw";
import vaultViewTable from "../../../../fixtures/ui/phone_vault_view_cases.json";
import exportDoneTable from "../../../../fixtures/ui/phone_export_done_cases.json";
import recordingViewTable from "../../../../fixtures/ui/phone_recording_view_cases.json";
import modelsViewTable from "../../../../fixtures/ui/phone_models_view_cases.json";
import finishViewTable from "../../../../fixtures/ui/phone_finish_view_cases.json";
import type {
  PhoneExportDone,
  PhoneFinishView,
  PhoneModelInstalled,
  PhoneModelsView,
  PhoneRecordingState,
  PhoneRecordingView,
  PhoneVaultView,
} from "./phone";
import { PHONE_COMMAND_FAILED, phoneRefusal } from "./tauri";

/** Calls method `name` of `ipc` with no arguments. */
function call(ipc: Ipc, name: string): unknown {
  return (ipc as unknown as Record<string, () => unknown>)[name]();
}

const others = Object.keys(commands).filter((n) => !(PHONE_COMMANDS as readonly string[]).includes(n));

describe("phone ipc", () => {
  it("phone ipc: names exactly the commands earshot-android registers", () => {
    const handler = /generate_handler!\[([^\]]*)\]/.exec(androidLib);
    if (handler === null) throw new Error("earshot-android registers no commands with generate_handler!");
    const registered = handler[1]
      .split(",")
      .map((s) => s.trim())
      .filter((s) => s !== "")
      // snake_case Rust names as the bindings name them.
      .map((s) => s.replace(/_([a-z])/g, (_, c: string) => c.toUpperCase()));
    expect([...PHONE_COMMANDS].sort()).toEqual(registered.sort());
    // The desktop's commands by their bindings' names; the phone's own (T10.5bc) are in neither
    // the bindings nor `Ipc`, and all of them are registered.
    const only = PHONE_ONLY_COMMANDS as readonly string[];
    for (const name of PHONE_COMMANDS) {
      if (only.includes(name)) expect(Object.keys(commands)).not.toContain(name);
      else expect(Object.keys(commands)).toContain(name);
    }
    for (const name of PHONE_ONLY_COMMANDS) expect(PHONE_COMMANDS).toContain(name);
  });

  it("phone ipc: passes the phone's commands to its base and nothing else", async () => {
    // A whole mock app behind it: anything that reached it would be recorded.
    const { ipc: base, calls: seen } = recordingIpc(createMockIpc());
    const { ipc: vault, calls: vaultSeen } = recordingIpc(createMockPhoneVault());
    const { ipc: recorder, calls: recorderSeen } = recordingIpc(createMockPhoneRecorder());
    const { ipc: about, calls: aboutSeen } = recordingIpc(createMockPhoneAbout());
    const { ipc: models, calls: modelsSeen } = recordingIpc(createMockPhoneModels());
    const { ipc: finish, calls: finishSeen } = recordingIpc(createMockPhoneFinish());
    const { ipc: recovery, calls: recoverySeen } = recordingIpc(createMockPhoneRecovery());
    const { ipc: summaries, calls: summariesSeen } = recordingIpc(createMockPhoneSummaries());
    const ipc = phoneIpc(base, vault, recorder, { about, models, finish, recovery, summaries });
    const list = await ipc.listMeetings();
    expect(list.meetings.map((m) => m.id)).toEqual(sampleMeetings().map((m) => m.id));
    await ipc.getMeeting(list.meetings[0].id);
    expect(await ipc.appInfo()).toEqual(await createMockIpc().appInfo());
    // The Speakers tab's commands (T10.2c), with their arguments passed on.
    const m = list.meetings[1].id;
    const voice = (await ipc.getMeeting(m)).speakers.find((s) => s.needs_name);
    if (voice === undefined) throw new Error("the sample meeting has no voice that needs a name");
    await ipc.listPersons();
    await ipc.speakerSample(m, voice.id);
    await ipc.ignoreSpeaker(m, voice.id);
    await ipc.unignoreSpeaker(m, voice.id);
    await ipc.linkSpeaker(m, voice.id, { kind: "New", name: "Dana Kowal" });
    await ipc.saveVoice(m, voice.id, { kind: "New", name: "Dana Kowal" });
    await ipc.notThisPerson(m, voice.id);
    // Pairing and the Sync section (T10.8d), with their arguments passed on.
    await ipc.syncView();
    await ipc.joinSync("https://sync.example.com", MOCK_SYNC_CODE);
    await ipc.syncDevices();
    await ipc.setSyncVoiceprints(true);
    await ipc.setSyncDictionary(false);
    expect((await ipc.setSyncDeviceName("Invented pocket")).device_name).toBe("Invented pocket");
    await ipc.removeSyncDevice();
    // The Obsidian vault folder (T10.5bc) reaches the vault, not the base.
    await ipc.phoneVault();
    await ipc.choosePhoneVault();
    await ipc.clearPhoneVault();
    // Export (T10.5c) reaches the vault too.
    await ipc.exportPhoneMeeting(m);
    expect(vaultSeen).toEqual(["phoneVault", "choosePhoneVault", "clearPhoneVault", "exportPhoneMeeting"]);
    // The recording screen (T10.4h) reaches the recorder, not the base.
    await ipc.startPhoneRecording();
    await ipc.phoneRecording();
    await ipc.stopPhoneRecording();
    await ipc.phoneRecordingNoteSeen(1);
    expect(recorderSeen).toEqual([
      "startPhoneRecording",
      "phoneRecording",
      "stopPhoneRecording",
      "phoneRecordingNoteSeen",
    ]);
    expect([...PHONE_RECORDING_COMMANDS].sort()).toEqual([...recorderSeen].sort());
    // The third-party notices (T10.6d) reach the about part, not the base.
    expect(await ipc.thirdPartyNotices()).toBe(MOCK_NOTICES);
    expect(aboutSeen).toEqual(["thirdPartyNotices"]);
    // The models page (T10.4g) reaches the models, not the base.
    await ipc.phoneModels();
    await ipc.downloadPhoneModel("parakeet-tdt-110m");
    await ipc.stopPhoneModelDownload("parakeet-tdt-110m");
    await ipc.removePhoneModel("parakeet-tdt-110m");
    const modelCalls = ["phoneModels", "downloadPhoneModel", "stopPhoneModelDownload", "removePhoneModel"];
    expect(modelsSeen).toEqual(modelCalls);
    expect([...PHONE_MODEL_COMMANDS]).toEqual(modelCalls);
    // Finishing a meeting (T10.4m) reaches the finish part, not the base.
    await ipc.finishPhoneMeeting(m);
    await ipc.phoneMeetingFinish(m);
    expect(finishSeen).toEqual(["finishPhoneMeeting", "phoneMeetingFinish"]);
    expect([...PHONE_FINISH_COMMANDS]).toEqual(finishSeen);
    // The recovery notice (T10.4n) reaches the recovery part, not the base.
    await ipc.phoneRecoveredRecordings();
    await ipc.phoneRecoveredSeen(m);
    expect(recoverySeen).toEqual(["phoneRecoveredRecordings", "phoneRecoveredSeen"]);
    expect([...PHONE_RECOVERY_COMMANDS]).toEqual(recoverySeen);
    // The Summaries section (T10.9b) reaches the summaries part, not the base.
    await ipc.phoneSummaries(true);
    await ipc.setPhoneSummaryOrder([{ kind: "Computer", device: "d" }], null);
    await ipc.pickPhoneService("OwnServer");
    await ipc.setPhoneApiKey("sk-ant-invented");
    await ipc.removePhoneApiKey();
    expect(summariesSeen).toEqual([...PHONE_SUMMARY_COMMANDS]);
    // The waiting banner's Stop (T10.9b) reaches the base.
    await ipc.stopWaitingSummary(m);
    expect(seen).toEqual([
      "listMeetings",
      "getMeeting",
      "appInfo",
      "getMeeting",
      "listPersons",
      "speakerSample",
      "ignoreSpeaker",
      "unignoreSpeaker",
      "linkSpeaker",
      "saveVoice",
      "notThisPerson",
      "syncView",
      "joinSync",
      "syncDevices",
      "setSyncVoiceprints",
      "setSyncDictionary",
      "setSyncDeviceName",
      "removeSyncDevice",
      "stopWaitingSummary",
    ]);
    expect([...PHONE_SYNC_COMMANDS].sort()).toEqual(seen.slice(-8, -1).sort());

    seen.length = 0;
    for (const name of others) {
      const result = call(ipc, name);
      await expect(result).rejects.toBeInstanceOf(IpcFailure);
      await expect(result).rejects.toMatchObject({ error: NOT_ON_PHONE });
    }
    for (const name of EVENT_METHODS) {
      const stop = await (call(ipc, name) as Promise<() => void>);
      expect(typeof stop).toBe("function");
      stop();
    }
    // Of the events, only what sync brought (T10.8e) reaches the base.
    expect(seen).toEqual([...PHONE_EVENTS]);
    expect(vaultSeen).toEqual(["phoneVault", "choosePhoneVault", "clearPhoneVault", "exportPhoneMeeting"]);
    expect(recorderSeen).toEqual([
      "startPhoneRecording",
      "phoneRecording",
      "stopPhoneRecording",
      "phoneRecordingNoteSeen",
    ]);
    expect(aboutSeen).toEqual(["thirdPartyNotices"]);
    expect(modelsSeen).toEqual(modelCalls);
    expect(finishSeen).toEqual(["finishPhoneMeeting", "phoneMeetingFinish"]);
  });

  it("phone ipc: without a finish part the finish commands are refused like any unregistered command", async () => {
    const ipc = phoneIpc(createMockIpc(), createMockPhoneVault(), createMockPhoneRecorder());
    for (const name of PHONE_FINISH_COMMANDS) {
      await expect((ipc as unknown as Record<string, (m: string) => Promise<unknown>>)[name]("m")).rejects.toMatchObject({
        error: NOT_ON_PHONE,
      });
    }
    await expect(NO_PHONE_FINISH.phoneMeetingFinish("m")).rejects.toBeInstanceOf(IpcFailure);
  });

  it("phone ipc: without models the model commands are refused like any unregistered command", async () => {
    const ipc = phoneIpc(createMockIpc(), createMockPhoneVault(), createMockPhoneRecorder());
    for (const name of PHONE_MODEL_COMMANDS) {
      await expect(call(ipc, name)).rejects.toMatchObject({ error: NOT_ON_PHONE });
    }
  });

  it("phone ipc: without an about part the notices are refused with the fixed copy", async () => {
    const ipc = phoneIpc(createMockIpc(), createMockPhoneVault(), createMockPhoneRecorder());
    await expect(ipc.thirdPartyNotices()).rejects.toMatchObject({ error: NOT_ON_PHONE });
    await expect(NO_ABOUT.thirdPartyNotices()).rejects.toBeInstanceOf(IpcFailure);
  });

  it("phone ipc: the refusal is fixed copy in the app's error shape", () => {
    expect(Object.keys(NOT_ON_PHONE).sort()).toEqual(["kind", "message", "retryable"]);
    expect(NOT_ON_PHONE.retryable).toBe(false);
  });

  it("phone ipc: the Android adapter invokes only the commands earshot-android registers", async () => {
    const invoked = vi.mocked(invoke);
    invoked.mockClear();
    const ipc = createAndroidIpc();
    await ipc.listMeetings();
    await ipc.getMeeting("0190f1a2-0000-7000-8000-000000000004");
    await ipc.appInfo();
    const [m, s] = ["0190f1a2-0000-7000-8000-000000000004", "0190f1a2-0000-7000-8000-000000000005"];
    await ipc.listPersons();
    await ipc.linkSpeaker(m, s, { kind: "New", name: "Dana Kowal" });
    await ipc.saveVoice(m, s, { kind: "Existing", person: "0190f1a2-0000-7000-8000-000000000006" });
    await ipc.ignoreSpeaker(m, s);
    await ipc.unignoreSpeaker(m, s);
    await ipc.notThisPerson(m, s);
    await ipc.speakerSample(m, s);
    await ipc.phoneVault();
    await ipc.choosePhoneVault();
    await ipc.clearPhoneVault();
    await ipc.exportPhoneMeeting(m);
    await ipc.startPhoneRecording();
    await ipc.stopPhoneRecording();
    await ipc.phoneRecording();
    await ipc.thirdPartyNotices();
    await ipc.phoneModels();
    await ipc.downloadPhoneModel("base.en");
    await ipc.stopPhoneModelDownload("base.en");
    await ipc.removePhoneModel("base.en");
    await ipc.finishPhoneMeeting(m);
    await ipc.phoneMeetingFinish(m);
    await ipc.phoneRecoveredRecordings();
    await ipc.phoneRecoveredSeen(m);
    await ipc.damagedItems();
    await ipc.repairFromSync();
    await ipc.damageBanner();
    await ipc.dismissDamageBanner();
    // The waiting banner's Stop and the Summaries section (T10.9b).
    await ipc.stopWaitingSummary(m);
    await ipc.phoneSummaries(false);
    await ipc.setPhoneSummaryOrder([{ kind: "Endpoint" }], { url: "https://api.anthropic.com", model: "invented" });
    await ipc.pickPhoneService("AnthropicApi");
    await ipc.setPhoneApiKey("sk-ant-invented");
    await ipc.removePhoneApiKey();
    for (const name of others) await expect(call(ipc, name)).rejects.toMatchObject({ error: NOT_ON_PHONE });
    for (const name of EVENT_METHODS) (await (call(ipc, name) as Promise<() => void>))();
    expect(invoked.mock.calls.map((c) => c[0])).toEqual([
      "list_meetings",
      "get_meeting",
      "app_info",
      "list_persons",
      "link_speaker",
      "save_voice",
      "ignore_speaker",
      "unignore_speaker",
      "not_this_person",
      "speaker_sample",
      "phone_vault",
      "choose_phone_vault",
      "clear_phone_vault",
      "export_phone_meeting",
      "start_phone_recording",
      "stop_phone_recording",
      "phone_recording",
      "third_party_notices",
      "phone_models",
      "download_phone_model",
      "stop_phone_model_download",
      "remove_phone_model",
      "finish_phone_meeting",
      "phone_meeting_finish",
      "phone_recovered_recordings",
      "phone_recovered_seen",
      "damaged_items",
      "repair_from_sync",
      "damage_banner",
      "dismiss_damage_banner",
      "stop_waiting_summary",
      "phone_summaries",
      "set_phone_summary_order",
      "pick_phone_service",
      "set_phone_api_key",
      "remove_phone_api_key",
    ]);
    // Their arguments, by the Rust commands' parameter names.
    expect(invoked.mock.calls[30][1]).toEqual({ meeting: m });
    expect(invoked.mock.calls[31][1]).toEqual({ computers: false });
    expect(invoked.mock.calls[32][1]).toEqual({
      steps: [{ kind: "Endpoint" }],
      endpoint: { url: "https://api.anthropic.com", model: "invented" },
    });
    expect(invoked.mock.calls[33][1]).toEqual({ service: "AnthropicApi" });
    expect(invoked.mock.calls[34][1]).toEqual({ key: "sk-ant-invented" });
    expect(invoked.mock.calls[35]).toHaveLength(1);
    // The events the phone listens to: the desktop's sync event (T10.8e) and damage event
    // (T10.8e2b).
    expect(vi.mocked(listen).mock.calls.map((c) => c[0])).toEqual(["sync-event", "damage-event"]);
    // The damage commands (T10.8e2b) take no arguments.
    for (const c of invoked.mock.calls.slice(26, 30)) expect(c).toHaveLength(1);
    // The vault folder's commands take no arguments; export names its meeting.
    for (const c of invoked.mock.calls.slice(10, 13)) expect(c).toHaveLength(1);
    expect(invoked.mock.calls[13][1]).toEqual({ meeting: m });
    // The recording screen's commands, the notices and the models list take no arguments; the
    // model commands (T10.4g) take the model's name.
    for (const c of invoked.mock.calls.slice(14, 19)) expect(c).toHaveLength(1);
    for (const c of invoked.mock.calls.slice(19, 22)) expect(c[1]).toEqual({ model: "base.en" });
    // The finish commands (T10.4m) name their meeting.
    for (const c of invoked.mock.calls.slice(22, 24)) expect(c[1]).toEqual({ meeting: m });
    // The recovery notice (T10.4n): the read takes no arguments, the seen names its meeting.
    expect(invoked.mock.calls[24]).toHaveLength(1);
    expect(invoked.mock.calls[25][1]).toEqual({ meeting: m });
    expect(invoked.mock.calls[1][1]).toEqual({ meeting: "0190f1a2-0000-7000-8000-000000000004" });
    expect(invoked.mock.calls[4][1]).toEqual({ meeting: m, speaker: s, choice: { kind: "New", name: "Dana Kowal" } });
    expect(invoked.mock.calls[9][1]).toEqual({ meeting: m, speaker: s });
  });

  it("phone ipc: the Android back button is Tauri's back-button listener, released on stop", async () => {
    const unregister = vi.fn(async () => {});
    let handler: (() => void) | undefined;
    vi.mocked(onBackButtonPress).mockImplementation(async (h) => {
      handler = () => h({ canGoBack: false });
      return { unregister } as unknown as Awaited<ReturnType<typeof onBackButtonPress>>;
    });
    const pressed = vi.fn();
    const stop = androidBackButton(pressed);
    await vi.waitFor(() => expect(handler).toBeDefined());
    handler?.();
    expect(pressed).toHaveBeenCalledTimes(1);
    stop();
    await vi.waitFor(() => expect(unregister).toHaveBeenCalledTimes(1));
  });

  it("phone ipc: a back-button listener stopped before it registered is released once it does", async () => {
    const unregister = vi.fn(async () => {});
    let registered: (() => void) | undefined;
    vi.mocked(onBackButtonPress).mockImplementation(
      () =>
        new Promise((resolve) => {
          registered = () => resolve({ unregister } as unknown as Awaited<ReturnType<typeof onBackButtonPress>>);
        }),
    );
    const stop = androidBackButton(() => {});
    stop();
    expect(unregister).not.toHaveBeenCalled();
    registered?.();
    await vi.waitFor(() => expect(unregister).toHaveBeenCalledTimes(1));
  });

  /** A refused promise that records whether anyone handles its rejection: `catch`, or `then`
   * with a rejection handler. (An unhandled rejection does not reliably fail a jsdom run.) */
  function watchedRefusal<T>() {
    const refused = Promise.reject<T>(new Error("refused"));
    refused.catch(() => {}); // the test's own handle, so the run never sees it
    const watch = { handled: false };
    const promise = {
      then(ok?: (v: T) => unknown, fail?: (e: unknown) => unknown) {
        if (fail !== undefined) watch.handled = true;
        return refused.then(ok, fail);
      },
      catch(fail: (e: unknown) => unknown) {
        watch.handled = true;
        return refused.catch(fail);
      },
    } as unknown as Promise<T>;
    return { promise, watch };
  }
  /** A fake registration: the handler Tauri would call, and the listener's unregister. */
  function fakeRegistration(unregister: () => Promise<void>) {
    const press: { handler?: () => void } = {};
    vi.mocked(onBackButtonPress).mockImplementation(async (h) => {
      press.handler = () => h({ canGoBack: false });
      return { unregister } as unknown as Awaited<ReturnType<typeof onBackButtonPress>>;
    });
    return press;
  }

  it("phone ipc: a page that goes away releases its back-button listener", async () => {
    const unregister = vi.fn(async () => {});
    const press = fakeRegistration(unregister);
    const stop = androidBackButton(() => {});
    await vi.waitFor(() => expect(press.handler).toBeDefined());
    window.dispatchEvent(new Event("pagehide"));
    await vi.waitFor(() => expect(unregister).toHaveBeenCalledTimes(1));
    // A stop after the page went away asks nothing more.
    stop();
    await Promise.resolve();
    expect(unregister).toHaveBeenCalledTimes(1);
  });

  it("phone ipc: a refused unregister is caught, and a later press retries it without acting", async () => {
    let refusals: { handled: boolean }[] = [];
    let refuse = true;
    const unregister = vi.fn(() => {
      if (!refuse) return Promise.resolve();
      const { promise, watch } = watchedRefusal<void>();
      refusals.push(watch);
      return promise;
    });
    const press = fakeRegistration(unregister);
    const pressed = vi.fn();
    const stop = androidBackButton(pressed);
    await vi.waitFor(() => expect(press.handler).toBeDefined());
    stop();
    await vi.waitFor(() => expect(unregister).toHaveBeenCalledTimes(1));
    expect(refusals.map((r) => r.handled)).toEqual([true]);
    // The channel is still registered: the press reaches the handler, which asks again and does
    // not act on it.
    press.handler?.();
    await vi.waitFor(() => expect(unregister).toHaveBeenCalledTimes(2));
    expect(refusals.map((r) => r.handled)).toEqual([true, true]);
    refuse = false;
    refusals = [];
    press.handler?.();
    await vi.waitFor(() => expect(unregister).toHaveBeenCalledTimes(3));
    expect(pressed).not.toHaveBeenCalled();
  });

  it("phone ipc: a refused registration is caught and its stop asks nothing", async () => {
    const { promise, watch } = watchedRefusal<Awaited<ReturnType<typeof onBackButtonPress>>>();
    vi.mocked(onBackButtonPress).mockImplementation(() => promise);
    const stop = androidBackButton(() => {});
    expect(watch.handled).toBe(true);
    stop();
    await new Promise((r) => setTimeout(r, 0));
  });

  it("phone ipc: the vault folder view has the shape earshot-android serialises", async () => {
    // The table's cases are the type (checked by tsc) and exactly its two keys.
    const cases: PhoneVaultView[] = vaultViewTable.cases;
    const shape = (v: PhoneVaultView) => [
      Object.keys(v).sort().join(","),
      v.name === null || typeof v.name,
      typeof v.usable,
    ];
    for (const c of cases) expect(shape(c)).toEqual(["name,usable", c.name === null || "string", "boolean"]);
    // The mock answers in the same shape.
    const vault = createMockPhoneVault({ chosen: { name: "Notes", usable: false } });
    expect(await vault.phoneVault()).toEqual(cases[2]);
    expect(await vault.clearPhoneVault()).toEqual(cases[0]);
    expect(await vault.choosePhoneVault()).toEqual({ ...cases[1], name: "Obsidian" });
  });

  it("phone ipc: an export's answer has the shape earshot-android serialises", async () => {
    // The table's cases are the type (checked by tsc) and exactly its one key.
    const cases: PhoneExportDone[] = exportDoneTable.cases;
    for (const c of cases) {
      expect(Object.keys(c)).toEqual(["note_path"]);
      expect(c.note_path === null || typeof c.note_path === "string").toBe(true);
    }
    // The mock answers in the same shape: shared with no folder, a path with one.
    const vault = createMockPhoneVault();
    expect(await vault.exportPhoneMeeting("m")).toEqual(cases[0]);
    await vault.choosePhoneVault();
    expect(Object.keys(await vault.exportPhoneMeeting("m"))).toEqual(["note_path"]);
    expect(await vault.exportPhoneMeeting("m")).toEqual({ note_path: mockNotePath("m") });
  });

  it("phone ipc: the recording view has the shape earshot-android serialises", async () => {
    // The table's cases are the type (checked by tsc) and exactly its nine keys.
    const cases: PhoneRecordingView[] = recordingViewTable.cases as PhoneRecordingView[];
    const states: PhoneRecordingState[] = recordingViewTable.states as PhoneRecordingState[];
    expect(states).toEqual(["idle", "starting", "recording", "stopping", "ended"]);
    for (const c of cases) {
      expect(Object.keys(c).sort()).toEqual([
        "elapsed_ms",
        "finishing",
        "level_dbfs",
        "note",
        "note_id",
        "note_recorded_ms",
        "problem",
        "speaking",
        "state",
      ]);
      expect(states).toContain(c.state);
      expect(typeof c.elapsed_ms).toBe("number");
      expect(c.level_dbfs === null || typeof c.level_dbfs === "number").toBe(true);
      expect(typeof c.speaking).toBe("boolean");
      expect(c.problem === null || typeof c.problem === "string").toBe(true);
      expect(c.note === null || typeof c.note === "string").toBe(true);
      expect(typeof c.finishing).toBe("boolean");
      expect(c.note_id === null || typeof c.note_id === "number").toBe(true);
      expect(c.note_recorded_ms === null || typeof c.note_recorded_ms === "number").toBe(true);
    }
    // The mock answers in the same shape.
    let now = 0;
    const recorder = createMockPhoneRecorder({ now: () => now });
    expect(await recorder.phoneRecording()).toEqual(cases[0]);
    await recorder.startPhoneRecording();
    now = 61_250;
    const on = await recorder.phoneRecording();
    expect(Object.keys(on).sort()).toEqual(Object.keys(cases[1]).sort());
    expect(on).toMatchObject({ state: "recording", elapsed_ms: 61_250, problem: null });
  });

  it("phone ipc: the models view has the shape earshot-android serialises", async () => {
    // The table's views are the type (checked by tsc) and exactly its keys.
    const views: PhoneModelsView[] = modelsViewTable.views as PhoneModelsView[];
    const installed: PhoneModelInstalled[] = modelsViewTable.installed as PhoneModelInstalled[];
    expect(installed).toEqual(["yes", "partly", "no"]);
    const keys = ["downloading", "held", "installed", "name", "problem", "removable", "size", "title"];
    const check = (v: PhoneModelsView) => {
      expect(Object.keys(v).sort()).toEqual(["models", "to_download"]);
      expect(typeof v.to_download).toBe("number");
      for (const m of v.models) {
        expect(Object.keys(m).sort()).toEqual(keys);
        expect(installed).toContain(m.installed);
        expect(m.problem === null || typeof m.problem === "string").toBe(true);
        for (const k of ["size", "held"] as const) expect(typeof m[k]).toBe("number");
        for (const k of ["removable", "downloading"] as const) expect(typeof m[k]).toBe("boolean");
      }
    };
    for (const v of views) check(v);
    // The mock answers in the same shape, listing what earshot-runtime's phone_models lists.
    let now = 0;
    const models = createMockPhoneModels({ now: () => now });
    const first = await models.phoneModels();
    check(first);
    // Nothing downloaded: every size is still to download.
    expect(first.to_download).toBe(MOCK_PHONE_MODELS.reduce((s, m) => s + m.size, 0));
    expect(views[0].to_download).toBe(mockToDownload(views[0].models));
    expect(first.models.map((m) => m.name)).toEqual([
      "speech-helpers",
      "parakeet-tdt-0.6b-v2",
      "parakeet-tdt-110m",
      "base.en",
    ]);
    expect(first.models.map((m) => m.title)).toEqual(MOCK_PHONE_MODELS.map((m) => m.title));
    // A download moves with the clock, Remove waits for it to stop, and an unlisted model is
    // refused.
    const on = await models.downloadPhoneModel("parakeet-tdt-110m");
    expect(on.models[2]).toMatchObject({ downloading: true, held: 0, removable: false });
    now = 1_000;
    expect((await models.phoneModels()).models[2].held).toBe(20_000_000);
    await expect(models.removePhoneModel("parakeet-tdt-110m")).rejects.toMatchObject({
      error: MOCK_REMOVE_WHILE_DOWNLOADING,
    });
    const stopped = await models.stopPhoneModelDownload("parakeet-tdt-110m");
    expect(stopped.models[2]).toMatchObject({ downloading: false, installed: "partly", removable: true });
    await expect(models.downloadPhoneModel("small.en")).rejects.toMatchObject({ error: MOCK_NOT_OFFERED });
    // The speech helpers and Whisper base.en are always kept.
    const all = createMockPhoneModels({ held: { "speech-helpers": 38_882_946, "base.en": 147_964_211 } });
    const kept = (await all.phoneModels()).models;
    expect(kept[0]).toMatchObject({ installed: "yes", removable: false });
    expect(kept[3]).toMatchObject({ installed: "yes", removable: false });
  });

  it("phone ipc: the finish view has the shape earshot-android serialises", async () => {
    // The table's cases are the type (checked by tsc) and exactly its three keys.
    const cases: PhoneFinishView[] = finishViewTable.cases;
    for (const c of cases) {
      expect(Object.keys(c).sort()).toEqual(["finishing", "note", "problem"]);
      expect(typeof c.finishing).toBe("boolean");
      expect(c.problem === null || typeof c.problem === "string").toBe(true);
      expect(c.note === null || typeof c.note === "string").toBe(true);
    }
    // The mock answers in the same shape: nothing, running, then how it ended.
    let now = 0;
    const finish = createMockPhoneFinish({ now: () => now, problem: cases[2].problem ?? undefined });
    expect(await finish.phoneMeetingFinish("m")).toEqual(cases[0]);
    expect(await finish.finishPhoneMeeting("m")).toEqual(cases[1]);
    // A second press while it runs starts nothing.
    now = MOCK_FINISH_MS - 1;
    expect(await finish.finishPhoneMeeting("m")).toEqual(cases[1]);
    now = MOCK_FINISH_MS;
    expect(await finish.phoneMeetingFinish("m")).toEqual(cases[2]);
    expect(await finish.phoneMeetingFinish("other")).toEqual(cases[0]);
  });

  it("phone ipc: the recovery mock keeps each notice until it is marked seen, as earshot-android does", async () => {
    const a = { meeting: "0190f1a2-0000-7000-8000-000000000001", saved_ms: 125_000 };
    const b = { meeting: "0190f1a2-0000-7000-8000-000000000002", saved_ms: 30_000 };
    const recovery = createMockPhoneRecovery({ recovered: [a, b] });
    expect(await recovery.phoneRecoveredRecordings()).toEqual([a, b]);
    expect(await recovery.phoneRecoveredRecordings()).toEqual([a, b]);
    await recovery.phoneRecoveredSeen(a.meeting);
    expect(await recovery.phoneRecoveredRecordings()).toEqual([b]);
    await recovery.phoneRecoveredSeen("not held");
    expect(await recovery.phoneRecoveredRecordings()).toEqual([b]);
    // Without a recovery part every call is refused, as an unregistered command.
    const bare = phoneIpc(createMockIpc(), createMockPhoneVault(), createMockPhoneRecorder());
    await expect(bare.phoneRecoveredRecordings()).rejects.toMatchObject({ error: NOT_ON_PHONE });
    await expect(bare.phoneRecoveredSeen(a.meeting)).rejects.toMatchObject({ error: NOT_ON_PHONE });
  });

  it("phone ipc: a phone command's refusal is the phone's error, an Error as it is, else fixed copy", () => {
    const phone = { kind: "vault_folder", message: "An invented refusal.", retryable: false };
    expect(phoneRefusal(phone)).toMatchObject({ error: phone });
    const thrown = new TypeError("an invented failure");
    expect(phoneRefusal(thrown)).toBe(thrown);
    for (const odd of ["text", 3, null, undefined, {}, { kind: "x", message: "", retryable: false }, { message: "m" }]) {
      const e = phoneRefusal(odd);
      expect(e).toBeInstanceOf(IpcFailure);
      expect(e).toMatchObject({ error: PHONE_COMMAND_FAILED });
      expect(e.message).not.toBe("");
    }
  });
});
