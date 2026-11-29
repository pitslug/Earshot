// The Sync mock against the shared table (T11.3a): every `address_cases` row gives its copy
// through the set up call, as the desktop's own tests run the same rows through the app's rule;
// refused commands use `command_problems`, the status line `problems`, and both maps hold the
// same words.

import { describe, expect, it } from "vitest";

import table from "../../../../fixtures/ui/sync_copy_cases.json";
import { IpcFailure } from "./ipc";
import {
  ADDRESS_TOO_LONG,
  MOCK_SYNC_CODE,
  MOCK_SYNC_SECRET,
  type SyncCommandName,
  canonicalCode,
  createSyncMock,
  refusedNote,
} from "./mockSync";

async function refusal(work: Promise<unknown>): Promise<IpcFailure | null> {
  try {
    await work;
    return null;
  } catch (e) {
    if (e instanceof IpcFailure) return e;
    throw e;
  }
}

describe("the Sync mock", () => {
  it("gives every address case its copy", async () => {
    expect(table.address_cases.length).toBeGreaterThanOrEqual(10);
    for (const c of table.address_cases) {
      const e = await refusal(createSyncMock().setUpSync(c.input, MOCK_SYNC_SECRET));
      if (c.copy === null) {
        expect(e, c.input).toBeNull();
      } else {
        expect(e?.error.kind, c.input).toBe("invalid_setting");
        expect(e?.error.message, c.input).toBe(c.copy);
      }
    }
  });

  it("refuses an address over 2048 characters", async () => {
    const at = `https://${"a".repeat(2_040)}.example.com`;
    const e = await refusal(createSyncMock().setUpSync(at, MOCK_SYNC_SECRET));
    expect(e?.error).toMatchObject({ kind: "invalid_setting", message: ADDRESS_TOO_LONG });
  });

  it("has the same words in the status and command copy, the stopping ones among them", () => {
    const status = Object.keys(table.problems).sort();
    expect(Object.keys(table.command_problems).sort()).toEqual(status);
    for (const word of table.stops) expect(status, word).toContain(word);
  });

  it("refuses a missing or wrong secret and pairing codes with the command copy", async () => {
    const sync = createSyncMock();
    const missing = await refusal(sync.setUpSync("https://sync.example.com", "  "));
    expect(missing?.error).toMatchObject({ kind: "invalid_setting", message: table.secret_missing });
    const wrong = await refusal(sync.setUpSync("https://sync.example.com", "not it"));
    expect(wrong?.error).toMatchObject({ kind: "sync", message: table.command_problems.bad_secret });
    for (const bad of ["", "AAAAA-BBBBB", "UUUUU-UUUUU-UUUUU-UUUUU-UUUUUU"]) {
      const e = await refusal(sync.joinSync("https://sync.example.com", bad));
      expect(e?.error, bad).toMatchObject({ kind: "sync", message: table.command_problems.bad_code });
    }
    const other = await refusal(sync.joinSync("https://sync.example.com", "00000-11111-22222-33333-444444"));
    expect(other?.error).toMatchObject({ kind: "sync", message: table.command_problems.no_slot });
    expect((await sync.syncView()).set_up).toBe(false);
    // Lower case, spaces and the look-alike letters read as the offered code.
    const typed = MOCK_SYNC_CODE.toLowerCase().replace(/-/g, " ").replace("0", "o").replace("1", "l");
    expect(canonicalCode(typed)).toBe(canonicalCode(MOCK_SYNC_CODE));
    const joined = await sync.joinSync("https://sync.example.com", typed);
    expect(joined).toMatchObject({ set_up: true, on: true, address: "https://sync.example.com" });
  });

  it("refuses a join on a computer that is set up with the table's already_set_up (T10.8l)", async () => {
    expect(table.already_set_up).toBe(
      "This computer is already set up for sync. Remove it from sync first, then join again.",
    );
    const set = await refusal(createSyncMock({ setUp: true }).joinSync("https://sync.example.com", MOCK_SYNC_CODE));
    expect(set?.error).toMatchObject({ kind: "already_set_up", message: table.already_set_up, retryable: false });
    const meanwhile = createSyncMock({ setUpMeanwhile: true });
    expect((await meanwhile.syncView()).set_up).toBe(false);
    const late = await refusal(meanwhile.joinSync("https://sync.example.com", MOCK_SYNC_CODE));
    expect(late?.error).toMatchObject({ kind: "already_set_up", message: table.already_set_up });
    expect((await meanwhile.syncView()).set_up).toBe(true);
    // A set up is refused the same way, after its own field checks.
    const setUp = createSyncMock({ setUp: true });
    const again = await refusal(setUp.setUpSync("https://sync.example.com", MOCK_SYNC_SECRET));
    expect(again?.error).toMatchObject({ kind: "already_set_up", message: table.already_set_up });
    // The phone keeps its own words.
    const phone = await refusal(
      createSyncMock({ setUp: true, phone: true }).joinSync("https://sync.example.com", MOCK_SYNC_CODE),
    );
    expect(phone?.error).toMatchObject({ kind: "already_paired", message: table.phone.already_paired });
  });

  it("refuses every command with its command copy", async () => {
    const commands: SyncCommandName[] = [
      "syncDevices",
      "offerSyncCode",
      "setSyncOn",
      "setSyncVoiceprints",
      "setSyncDictionary",
      "syncNow",
      "removeSyncDevice",
      "removeOtherSyncDevice",
    ];
    for (const name of commands) {
      const sync = createSyncMock({ setUp: true, refuse: { [name]: "unreachable" } });
      const call = sync[name] as (...args: unknown[]) => Promise<unknown>;
      const e = await refusal(call(true));
      expect(e?.error, name).toMatchObject({ kind: "sync", message: table.command_problems.unreachable });
    }
  });

  it("names its problems with the status copy", async () => {
    const view = await createSyncMock({ setUp: true, problem: "key_mismatch" }).syncView();
    expect(view.problem).toBe(table.problems.key_mismatch);
    expect(view.stopped).toBe(true);
  });

  it("words the items it could not seal from the table, with their count (T14.43)", async () => {
    expect(refusedNote(0)).toBeNull();
    expect(refusedNote(1)).toBe(table.refused_note.one);
    expect(refusedNote(12)).toBe(table.refused_note.many.replace("{count}", () => "12"));
    expect((await createSyncMock({ setUp: true }).syncView()).refused_note).toBeNull();
    const view = await createSyncMock({ setUp: true, refused: 2 }).syncView();
    expect(view.refused_note).toBe(table.refused_note.many.replace("{count}", () => "2"));
  });

  it("removes another computer and refuses this one or an unknown id with the table's copy (T11.6c)", async () => {
    const sync = createSyncMock({ setUp: true });
    const before = await sync.syncDevices();
    const me = before.find((d) => d.this_device);
    const other = before.find((d) => !d.this_device);
    if (me === undefined || other === undefined) throw new Error("the default list has both");
    for (const id of [me.id, "not-an-id", ""]) {
      const e = await refusal(sync.removeOtherSyncDevice(id));
      expect(e?.error, id).toMatchObject({ kind: "invalid_setting", message: table.remove_other.not_another });
    }
    // An id the server does not list changes nothing, as in Rust.
    const unknown = await sync.removeOtherSyncDevice("00000000-0000-7000-8000-000000000001");
    expect(unknown.devices).toEqual(before);
    const left = (await sync.removeOtherSyncDevice(other.id)).devices;
    expect(left?.map((d) => d.id)).toEqual(before.filter((d) => d.id !== other.id).map((d) => d.id));
    expect(await sync.syncDevices()).toEqual(left);
    // Not set up: no key to ask with, the Rust order (an id first, then the vault).
    const lone = createSyncMock();
    const e = await refusal(lone.removeOtherSyncDevice(other.id));
    expect(e?.error).toMatchObject({ kind: "sync", message: table.command_problems.vault });
    // Every id is whole and distinct, and begins with the short id.
    expect(new Set(before.map((d) => d.id)).size).toBe(before.length);
    for (const d of before) expect(d.id.startsWith(d.short_id)).toBe(true);
  });

  it("starts a stopped sync on sync now", async () => {
    const sync = createSyncMock({ setUp: true, running: false });
    expect((await sync.syncView()).running).toBe(false);
    expect((await sync.syncNow()).running).toBe(true);
  });
});
