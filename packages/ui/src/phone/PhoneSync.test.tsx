// The phone's Sync section on Settings (T10.8d): join with a pairing code (the desktop's form),
// refusals in the phone's words, the devices, the Dictionary and voiceprint switches with the
// desktop's defaults, and removing the phone, over the phone's allow-list only.
import { cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it } from "vitest";

import table from "../../../../fixtures/ui/sync_copy_cases.json";
import { SAMPLE_NOW, createMockIpc } from "../ipc";
import { phoneIpc } from "../ipc/phone";
import { createMockPhoneVault } from "../ipc/mockPhoneVault";
import { createMockPhoneRecorder } from "../ipc/mockPhoneRecorder";
import { MOCK_SYNC_CODE, type SyncMockData } from "../ipc/mockSync";
import { recordingIpc } from "../test/recordingIpc";
import { createManualTimer } from "../time";
import { PHONE_SYNC, PhoneRoot, phoneDeviceName } from "./PhoneShell";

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
  return { calls, user };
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
    expect(PHONE_SYNC.remove).toBe("Remove this phone");
    for (const text of Object.values(PHONE_SYNC)) expect(text.toLowerCase()).not.toContain("this computer");
  });

  it("phone sync: joins with a pairing code, lists the devices and says sync does not run yet", async () => {
    const { user, calls } = renderSync();
    const region = await openSync(user);
    expect(within(region).getByText(PHONE_SYNC.intro)).toBeInTheDocument();
    expect(within(region).getByText(PHONE_SYNC.join_how)).toBeInTheDocument();
    await joinWith(user, region, "https://sync.example.com", MOCK_SYNC_CODE);
    expect(await within(region).findByText("https://sync.example.com")).toBeInTheDocument();
    expect(within(region).getByText(PHONE_SYNC.not_running)).toBeInTheDocument();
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
