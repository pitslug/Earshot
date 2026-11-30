// The phone's Sync section on Settings (T10.8d): join with a pairing code (the desktop's form),
// refusals in the phone's words, the devices, the Dictionary and voiceprint switches with the
// desktop's defaults, and removing the phone, over the phone's allow-list only.
import { act, cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it } from "vitest";

import table from "../../../../fixtures/ui/sync_copy_cases.json";
import { IpcFailure, SAMPLE_NOW, type SyncEvent, createMockIpc, sampleMeetings } from "../ipc";
import { phoneIpc } from "../ipc/phone";
import { createMockPhoneVault } from "../ipc/mockPhoneVault";
import { createMockPhoneRecorder } from "../ipc/mockPhoneRecorder";
import { MOCK_SYNC_CODE, type SyncMockData } from "../ipc/mockSync";
import { recordingIpc } from "../test/recordingIpc";
import { createManualTimer } from "../time";
import { PHONE_SYNC, PhoneRoot, SYNC_VIEW_POLL_MS, phoneDeviceName } from "./PhoneShell";

afterEach(cleanup);

function renderSync(sync: SyncMockData = {}) {
  const timer = createManualTimer(SAMPLE_NOW);
  const { ipc, calls } = recordingIpc(
    phoneIpc(
      createMockIpc({ now: SAMPLE_NOW, sync: { phone: true, ...sync } }),
      createMockPhoneVault(),
      createMockPhoneRecorder({ now: timer.now }),
    ),
  );
  const user = userEvent.setup();
  render(<PhoneRoot ipc={ipc} timer={timer} />);
  return { calls, user, timer };
}

async function openSync(user: ReturnType<typeof userEvent.setup>) {
  await waitFor(() => expect(screen.queryByRole("progressbar", { name: "Loading meetings" })).toBeNull());
  await user.click(within(screen.getByRole("navigation", { name: "Sections" })).getByRole("button", { name: "Settings" }));
  return screen.getByRole("region", { name: "Sync" });
}

async function joinWith(user: ReturnType<typeof userEvent.setup>, region: HTMLElement, address: string, code: string) {
  const form = await within(region).findByRole("form", { name: "Join with a pairing code" });
  await user.clear(within(form).getByRole("textbox", { name: "Server address" }));
  await user.type(within(form).getByRole("textbox", { name: "Server address" }), address);
  await user.type(within(form).getByRole("textbox", { name: "Pairing code" }), code);
  await user.click(within(form).getByRole("button", { name: "Join" }));
  return form;
}

describe("phone sync", () => {
  it("phone sync: the phone's words, pinned verbatim", () => {
    expect(PHONE_SYNC.intro).toBe(
      "Sync keeps your meetings the same on this phone and your computers, through a sync server you run yourself. The server stores them encrypted and cannot read them.",
    );
    expect(PHONE_SYNC.this_device).toBe("This phone");
    expect(PHONE_SYNC.running).toBe("This phone syncs while Earshot is open on it, and stops when you leave the app.");
    expect(PHONE_SYNC.not_running).toBe("This phone is not syncing right now.");
    expect(PHONE_SYNC.remove).toBe("Remove this phone");
    // The rename form (T10.8q): the label and hint are the owner's words (2026-12-01); the
    // button is the desktop's existing "Save name", reused on the phone.
    expect(PHONE_SYNC.name_label).toBe("This phone's name");
    expect(PHONE_SYNC.name_explained).toBe("How your other devices show this phone. Leave it empty to use Phone.");
    expect(PHONE_SYNC.name_save).toBe("Save name");
    // The mock's phone default is the table's own name (pinned to `PHONE_NAME` in Rust).
    expect(table.phone.own_name).toBe("Phone");
    for (const text of Object.values(PHONE_SYNC)) expect(text.toLowerCase()).not.toContain("this computer");
  });

  it("phone sync: joins with a pairing code, lists the devices and shows sync running", async () => {
    const { user, calls } = renderSync();
    const region = await openSync(user);
    expect(within(region).getByText(PHONE_SYNC.intro)).toBeInTheDocument();
    expect(within(region).getByText(PHONE_SYNC.join_how)).toBeInTheDocument();
    await joinWith(user, region, "https://sync.example.com", MOCK_SYNC_CODE);
    expect(await within(region).findByText("https://sync.example.com")).toBeInTheDocument();
    // The join answers once the lifecycle has started sync (T10.8e review).
    expect(within(region).getByText(PHONE_SYNC.running)).toBeInTheDocument();
    expect(within(region).queryByText(PHONE_SYNC.not_running)).toBeNull();
    const list = await within(region).findByRole("list", { name: PHONE_SYNC.devices });
    expect(within(list).getByText(PHONE_SYNC.this_device)).toBeInTheDocument();
    expect(within(list).getByText("Laptop")).toBeInTheDocument();
    expect(within(list).getByText("Device b71d04a8")).toBeInTheDocument();
    // The desktop's defaults: Dictionary on, voiceprints off.
    expect(within(region).getByRole("switch", { name: "Sync Dictionary words" })).toBeChecked();
    expect(within(region).getByRole("switch", { name: "Sync voiceprints" })).not.toBeChecked();
    expect(calls).toEqual(expect.arrayContaining(["syncView", "joinSync", "syncDevices"]));
    // Never anything a phone does not register (setting up the first device, pairing codes).
    expect(calls).not.toContain("setUpSync");
    expect(calls).not.toContain("offerSyncCode");
  });

  it("phone sync: a refused join shows the phone's words and clears the code", async () => {
    const { user } = renderSync();
    const region = await openSync(user);
    const http = await joinWith(user, region, "http://sync.example.com", MOCK_SYNC_CODE);
    expect(await within(http).findByText(table.phone.address_not_https)).toBeInTheDocument();
    expect(within(http).getByRole("textbox", { name: "Pairing code" })).toHaveValue("");
    const bad = await joinWith(user, region, "https://sync.example.com", "not a code");
    expect(await within(bad).findByText(table.command_problems.bad_code)).toBeInTheDocument();
    const wrong = await joinWith(user, region, "https://sync.example.com", "ZZZZZ-ZZZZZ-ZZZZZ-ZZZZZ-ZZZZZ1");
    expect(await within(wrong).findByText(table.command_problems.no_slot)).toBeInTheDocument();
  });

  it("phone sync: a join on a phone paired meanwhile shows it paired, with Remove (T10.8l)", async () => {
    const { user } = renderSync({ setUpMeanwhile: true, running: false });
    const region = await openSync(user);
    await joinWith(user, region, "https://sync.example.com", MOCK_SYNC_CODE);
    expect(await within(region).findByText(table.phone.already_paired)).toBeInTheDocument();
    expect(within(region).getByRole("button", { name: PHONE_SYNC.remove })).toBeInTheDocument();
    expect(within(region).queryByRole("form", { name: "Join with a pairing code" })).toBeNull();
    // Removed as the copy says: the join form comes back without the refusal.
    await user.click(within(region).getByRole("button", { name: PHONE_SYNC.remove }));
    await user.click(within(region).getByRole("button", { name: "Remove" }));
    const form = await within(region).findByRole("form", { name: "Join with a pairing code" });
    expect(within(form).queryByText(table.phone.already_paired)).toBeNull();
    expect(within(region).queryByText(table.phone.already_paired)).toBeNull();
  });

  it("phone sync: a paired phone's status line is in the phone's words", async () => {
    const { user } = renderSync({ setUp: true, running: false, problem: "vault", refused: 2 });
    const region = await openSync(user);
    expect(await within(region).findByText(table.phone.problems.vault)).toBeInTheDocument();
    expect(within(region).getByText(table.phone.refused_note.many.replace("{count}", "2"))).toBeInTheDocument();
  });

  it("phone sync: the switches change what syncs", async () => {
    const { user, calls } = renderSync({ setUp: true, running: false });
    const region = await openSync(user);
    const dictionary = await within(region).findByRole("switch", { name: "Sync Dictionary words" });
    await user.click(dictionary);
    await waitFor(() => expect(dictionary).not.toBeChecked());
    const voiceprints = within(region).getByRole("switch", { name: "Sync voiceprints" });
    await user.click(voiceprints);
    await waitFor(() => expect(voiceprints).toBeChecked());
    expect(calls).toEqual(expect.arrayContaining(["setSyncDictionary", "setSyncVoiceprints"]));
  });

  it("phone sync: in one visit, joins, changes both switches, removes the phone and offers Join again", async () => {
    const { user, calls } = renderSync();
    const region = await openSync(user);
    await joinWith(user, region, "https://sync.example.com", MOCK_SYNC_CODE);
    await within(region).findByText(PHONE_SYNC.this_device);
    const dictionary = within(region).getByRole("switch", { name: "Sync Dictionary words" });
    await user.click(dictionary);
    await waitFor(() => expect(dictionary).not.toBeChecked());
    const voiceprints = within(region).getByRole("switch", { name: "Sync voiceprints" });
    await user.click(voiceprints);
    await waitFor(() => expect(voiceprints).toBeChecked());
    await user.click(within(region).getByRole("button", { name: PHONE_SYNC.remove }));
    await user.click(within(within(region).getByRole("group", { name: PHONE_SYNC.remove })).getByRole("button", { name: "Remove" }));
    const form = await within(region).findByRole("form", { name: "Join with a pairing code" });
    expect(within(form).getByRole("button", { name: "Join" })).toBeInTheDocument();
    expect(within(region).queryByText(PHONE_SYNC.this_device)).toBeNull();
    expect(calls).toEqual(
      expect.arrayContaining(["joinSync", "syncDevices", "setSyncDictionary", "setSyncVoiceprints", "removeSyncDevice"]),
    );
  });

  it("phone sync: renames this phone with its own button and shows a refusal under it (T10.8q)", async () => {
    const { user, calls } = renderSync({ setUp: true, running: false });
    const region = await openSync(user);
    const form = await within(region).findByRole("form", { name: "This phone's name" });
    const field = within(form).getByRole("textbox", { name: "This phone's name" });
    // The phone's own name until renamed.
    expect(field).toHaveValue("Phone");
    expect(
      within(form).getByText("How your other devices show this phone. Leave it empty to use Phone."),
    ).toBeInTheDocument();
    const save = within(form).getByRole("button", { name: "Save name" });
    expect(save).toBeDisabled();
    await user.clear(field);
    await user.type(field, "x".repeat(65));
    await user.click(save);
    expect(await within(form).findByText(table.device_name_too_long)).toBeInTheDocument();
    await user.clear(field);
    await user.type(field, " Invented pocket ");
    await user.click(within(form).getByRole("button", { name: "Save name" }));
    await waitFor(() => expect(field).toHaveValue("Invented pocket"));
    expect(within(form).queryByText(table.device_name_too_long)).toBeNull();
    expect(within(form).getByRole("button", { name: "Save name" })).toBeDisabled();
    // Empty goes back to the phone's own name, shown in the field, and Save turns off again.
    await user.clear(field);
    await user.click(within(form).getByRole("button", { name: "Save name" }));
    await waitFor(() => expect(field).toHaveValue("Phone"));
    expect(within(form).getByRole("button", { name: "Save name" })).toBeDisabled();
    expect(calls.filter((c) => c === "setSyncDeviceName")).toHaveLength(3);
    // This phone's row in the list stays "This phone".
    const list = within(region).getByRole("list", { name: PHONE_SYNC.devices });
    expect(within(list).getByText(PHONE_SYNC.this_device)).toBeInTheDocument();
    expect(within(list).queryByText("Invented pocket")).toBeNull();
  });

  it("phone sync: takes no typing in the name while its save is in flight (T10.8q)", async () => {
    const timer = createManualTimer(SAMPLE_NOW);
    const base = createMockIpc({ now: SAMPLE_NOW, sync: { phone: true, setUp: true, running: false } });
    let release = () => {};
    const gate = new Promise<void>((r) => (release = r));
    const saveName = base.setSyncDeviceName;
    base.setSyncDeviceName = async (name) => {
      await gate;
      return saveName(name);
    };
    const ipc = phoneIpc(base, createMockPhoneVault(), createMockPhoneRecorder({ now: timer.now }));
    const user = userEvent.setup();
    render(<PhoneRoot ipc={ipc} timer={timer} />);
    const region = await openSync(user);
    const form = await within(region).findByRole("form", { name: PHONE_SYNC.name_label });
    const field = within(form).getByRole("textbox", { name: PHONE_SYNC.name_label });
    expect(field).toBeEnabled();
    await user.clear(field);
    await user.type(field, "Invented pocket");
    await user.click(within(form).getByRole("button", { name: PHONE_SYNC.name_save }));
    await waitFor(() => expect(field).toBeDisabled());
    await act(async () => release());
    await waitFor(() => expect(field).toBeEnabled());
    expect(field).toHaveValue("Invented pocket");
  });

  it("phone sync: removing the phone is confirmed in place, and Cancel keeps it", async () => {
    const { user, calls } = renderSync({ setUp: true, running: false });
    const region = await openSync(user);
    await user.click(await within(region).findByRole("button", { name: PHONE_SYNC.remove }));
    const confirm = within(region).getByRole("group", { name: PHONE_SYNC.remove });
    expect(within(confirm).getByText(PHONE_SYNC.remove_explained)).toBeInTheDocument();
    await user.click(within(confirm).getByRole("button", { name: "Cancel" }));
    expect(calls).not.toContain("removeSyncDevice");
    await user.click(within(region).getByRole("button", { name: PHONE_SYNC.remove }));
    await user.click(within(within(region).getByRole("group", { name: PHONE_SYNC.remove })).getByRole("button", { name: "Remove" }));
    expect(await within(region).findByRole("form", { name: "Join with a pairing code" })).toBeInTheDocument();
    expect(calls).toContain("removeSyncDevice");
  });

  it("phone sync: an unnamed device is named by its short id, this phone as this phone", () => {
    const d = {
      this_device: false,
      name: null,
      online: false,
      recording: false,
      offers_summaries: false,
      writer: null,
      id: "x",
      short_id: "abcd1234",
      joined_unix_s: 0,
      seen_s_ago: 0,
    };
    expect(phoneDeviceName(d)).toBe("Device abcd1234");
    expect(phoneDeviceName({ ...d, name: "Study" })).toBe("Study");
    expect(phoneDeviceName({ ...d, this_device: true, name: "Phone" })).toBe("This phone");
  });
});

describe("phone sync refusals", () => {
  it("phone sync: a refused change shows why and reads the section again", async () => {
    const { user, calls } = renderSync({ setUp: true, running: false, refuse: { removeSyncDevice: "unreachable" } });
    const region = await openSync(user);
    await within(region).findByRole("button", { name: PHONE_SYNC.remove });
    const reads = () => calls.filter((c) => c === "syncView").length;
    expect(reads()).toBe(1);
    await user.click(within(region).getByRole("button", { name: PHONE_SYNC.remove }));
    await user.click(within(within(region).getByRole("group", { name: PHONE_SYNC.remove })).getByRole("button", { name: "Remove" }));
    expect(await within(region).findByText(table.command_problems.unreachable)).toBeInTheDocument();
    await waitFor(() => expect(reads()).toBe(2));
    // Still paired, and still not syncing.
    expect(within(region).getByText(PHONE_SYNC.not_running)).toBeInTheDocument();
  });
});

describe("phone sync events", () => {
  /** The phone over the mock, with the sync events it subscribes to held so a test can send one. */
  function renderWithEvents(base = createMockIpc({ now: SAMPLE_NOW, sync: { phone: true, setUp: true } })) {
    const timer = createManualTimer(SAMPLE_NOW);
    const handlers = new Set<(e: SyncEvent) => void>();
    const { ipc, calls } = recordingIpc(
      phoneIpc(
        {
          ...base,
          onSyncEvent: async (h) => {
            handlers.add(h);
            return () => handlers.delete(h);
          },
        },
        createMockPhoneVault(),
        createMockPhoneRecorder({ now: timer.now }),
      ),
    );
    const user = userEvent.setup();
    render(<PhoneRoot ipc={ipc} timer={timer} />);
    const send = (e: SyncEvent) => act(async () => [...handlers].forEach((h) => h(e)));
    return { calls, user, send, handlers };
  }

  const loaded = () =>
    waitFor(() => expect(screen.queryByRole("progressbar", { name: "Loading meetings" })).toBeNull());

  it("phone sync events: the list reads again quietly when sync brings something", async () => {
    const { calls, send } = renderWithEvents();
    await loaded();
    const reads = () => calls.filter((c) => c === "listMeetings").length;
    await waitFor(() => expect(calls).toContain("onSyncEvent"));
    expect(reads()).toBe(1);
    await send({ meetings: ["an-invented-id"], people: false });
    await waitFor(() => expect(reads()).toBe(2));
    expect(screen.queryByRole("progressbar", { name: "Loading meetings" })).toBeNull();
    await send({ meetings: [], people: true });
    await waitFor(() => expect(reads()).toBe(3));
  });

  it("phone sync events: an open meeting reads again for its own id or a person, and goes back when deleted", async () => {
    const base = createMockIpc({ now: SAMPLE_NOW, sync: { phone: true, setUp: true } });
    const item = sampleMeetings(SAMPLE_NOW)[1];
    let gone = false;
    const getMeeting = base.getMeeting.bind(base);
    const { calls, user, send } = renderWithEvents({
      ...base,
      getMeeting: (m: string) =>
        gone
          ? Promise.reject(new IpcFailure({ kind: "meeting_not_found", message: "This meeting no longer exists.", retryable: false }))
          : getMeeting(m),
    });
    await loaded();
    await user.click(screen.getByRole("button", { name: new RegExp(`^${item.title}`) }));
    await screen.findByRole("heading", { level: 1, name: item.title });
    const reads = () => calls.filter((c) => c === "getMeeting").length;
    expect(reads()).toBe(1);
    // Another meeting changed: this one is not read again.
    await send({ meetings: ["another-invented-id"], people: false });
    expect(reads()).toBe(1);
    await send({ meetings: [item.id], people: false });
    await waitFor(() => expect(reads()).toBe(2));
    await send({ meetings: [], people: true });
    await waitFor(() => expect(reads()).toBe(3));
    // Deleted on another device: back to the list, with no error.
    gone = true;
    await send({ meetings: [item.id], people: false });
    await screen.findByRole("heading", { level: 1, name: "Meetings" });
    expect(screen.queryByText("This meeting no longer exists.")).toBeNull();
  });

  it("phone sync events: an older list read never replaces a newer one", async () => {
    const base = createMockIpc({ now: SAMPLE_NOW, sync: { phone: true, setUp: true } });
    const all = await base.listMeetings();
    const held: ((v: typeof all) => void)[] = [];
    const { send } = renderWithEvents({
      ...base,
      listMeetings: () => new Promise((resolve) => held.push(resolve)),
    });
    await waitFor(() => expect(held).toHaveLength(1));
    // The first load is still out when sync brings something: the sync read answers first.
    await send({ meetings: [], people: true });
    await waitFor(() => expect(held).toHaveLength(2));
    const newer = { ...all, meetings: all.meetings.slice(0, 1) };
    await act(async () => held[1](newer));
    await waitFor(() => expect(screen.getAllByRole("button", { name: new RegExp(`^${all.meetings[0].title}`) })).toHaveLength(1));
    // The first load answers late, with the older list: it is not applied.
    await act(async () => held[0](all));
    expect(screen.queryByRole("button", { name: new RegExp(`^${all.meetings[1].title}`) })).toBeNull();
  });

  it("phone sync events: an older meeting read never replaces a newer one", async () => {
    const base = createMockIpc({ now: SAMPLE_NOW, sync: { phone: true, setUp: true } });
    const item = sampleMeetings(SAMPLE_NOW)[1];
    const real = await base.getMeeting(item.id);
    const held: ((d: typeof real) => void)[] = [];
    const { user, send } = renderWithEvents({
      ...base,
      getMeeting: () => new Promise((resolve) => held.push(resolve)),
    });
    await waitFor(() => expect(screen.queryByRole("progressbar", { name: "Loading meetings" })).toBeNull());
    await user.click(screen.getByRole("button", { name: new RegExp(`^${item.title}`) }));
    await waitFor(() => expect(held).toHaveLength(1));
    await act(async () => held[0](real));
    await screen.findByRole("heading", { level: 1, name: item.title });
    // Two sync reads: the second answers first, with a new title; the first answers late.
    await send({ meetings: [item.id], people: false });
    await send({ meetings: [item.id], people: false });
    await waitFor(() => expect(held).toHaveLength(3));
    // The summary's TL;DR tells the two reads apart.
    const titled = (tldr: string) => ({ ...real, summary: real.summary && { ...real.summary, tldr } });
    expect(real.summary).not.toBeNull();
    await act(async () => held[2](titled("An invented newer TL;DR.")));
    await screen.findByText("An invented newer TL;DR.");
    await act(async () => held[1](titled("An invented older TL;DR.")));
    expect(screen.getByText("An invented newer TL;DR.")).toBeInTheDocument();
    expect(screen.queryByText("An invented older TL;DR.")).toBeNull();
  });

  it("phone sync events: the Sync section reads whether sync runs again while it is open", async () => {
    const base = createMockIpc({ now: SAMPLE_NOW, sync: { phone: true, setUp: true, running: false } });
    let reads = 0;
    const timer = createManualTimer(SAMPLE_NOW);
    const ipc = phoneIpc(
      {
        ...base,
        syncView: async () => {
          reads += 1;
          return { ...(await base.syncView()), running: reads > 1 };
        },
      },
      createMockPhoneVault(),
      createMockPhoneRecorder({ now: timer.now }),
    );
    const user = userEvent.setup();
    render(<PhoneRoot ipc={ipc} timer={timer} />);
    await waitFor(() => expect(screen.queryByRole("progressbar", { name: "Loading meetings" })).toBeNull());
    await user.click(within(screen.getByRole("navigation", { name: "Sections" })).getByRole("button", { name: "Settings" }));
    const region = screen.getByRole("region", { name: "Sync" });
    expect(await within(region).findByText(PHONE_SYNC.not_running)).toBeInTheDocument();
    await act(async () => timer.advance(SYNC_VIEW_POLL_MS - 1));
    expect(reads).toBe(1);
    await act(async () => timer.advance(1));
    expect(await within(region).findByText(PHONE_SYNC.running)).toBeInTheDocument();
  });
  it("phone sync events: a screen that unmounts stops listening", async () => {
    const { user, handlers } = renderWithEvents();
    await loaded();
    await waitFor(() => expect(handlers.size).toBe(1));
    await user.click(within(screen.getByRole("navigation", { name: "Sections" })).getByRole("button", { name: "Settings" }));
    await waitFor(() => expect(handlers.size).toBe(0));
  });
});
