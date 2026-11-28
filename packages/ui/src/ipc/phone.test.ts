// The phone's `Ipc` (T10.2b2): only the commands `earshot-android` registers reach anything;
// every other command is refused with fixed copy and every event subscribes to nothing.
import { describe, expect, it, vi } from "vitest";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(async () => ({ meetings: [] })) }));
vi.mock("@tauri-apps/api/event", () => ({}));
vi.mock("@tauri-apps/api/app", () => ({ onBackButtonPress: vi.fn() }));

import { onBackButtonPress } from "@tauri-apps/api/app";
import { invoke } from "@tauri-apps/api/core";

import { commands } from "./bindings";
import { EVENT_METHODS, type Ipc, IpcFailure } from "./ipc";
import { createMockIpc, sampleMeetings } from "./mock";
import { NOT_ON_PHONE, PHONE_COMMANDS, phoneIpc } from "./phone";
import { androidBackButton, createAndroidIpc } from "./tauri";
import { recordingIpc } from "../test/recordingIpc";
import androidLib from "../../../../apps/android/src-tauri/src/lib.rs?raw";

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
    for (const name of PHONE_COMMANDS) expect(Object.keys(commands)).toContain(name);
  });

  it("phone ipc: passes the phone's commands to its base and nothing else", async () => {
    // A whole mock app behind it: anything that reached it would be recorded.
    const { ipc: base, calls: seen } = recordingIpc(createMockIpc());
    const ipc = phoneIpc(base);
    const list = await ipc.listMeetings();
    expect(list.meetings.map((m) => m.id)).toEqual(sampleMeetings().map((m) => m.id));
    await ipc.getMeeting(list.meetings[0].id);
    expect(await ipc.appInfo()).toEqual(await createMockIpc().appInfo());
    expect(seen).toEqual(["listMeetings", "getMeeting", "appInfo"]);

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
    expect(seen).toEqual([]);
  });

  it("phone ipc: the refusal is fixed copy in the app's error shape", () => {
    expect(Object.keys(NOT_ON_PHONE).sort()).toEqual(["kind", "message", "retryable"]);
    expect(NOT_ON_PHONE.retryable).toBe(false);
  });

  it("phone ipc: the Android adapter invokes only list_meetings, get_meeting and app_info", async () => {
    const invoked = vi.mocked(invoke);
    invoked.mockClear();
    const ipc = createAndroidIpc();
    await ipc.listMeetings();
    await ipc.getMeeting("0190f1a2-0000-7000-8000-000000000004");
    await ipc.appInfo();
    for (const name of others) await expect(call(ipc, name)).rejects.toMatchObject({ error: NOT_ON_PHONE });
    for (const name of EVENT_METHODS) (await (call(ipc, name) as Promise<() => void>))();
    expect(invoked.mock.calls.map((c) => c[0])).toEqual(["list_meetings", "get_meeting", "app_info"]);
    expect(invoked.mock.calls[1][1]).toEqual({ meeting: "0190f1a2-0000-7000-8000-000000000004" });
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
});