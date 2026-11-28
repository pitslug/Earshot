// The phone's `Ipc` (T10.2b2). `earshot-android` registers only some of the desktop's commands;
// the phone's screens must call nothing else, and shared code that asks for anything else gets a
// fixed refusal instead of a Tauri error about an unknown command.

import { commands } from "./bindings";
import { EVENT_METHODS, type Ipc, type IpcError, IpcFailure } from "./ipc";

/** The commands `earshot-android` registers (`apps/android/src-tauri`), by their `Ipc` names. A
 * command joins this list in the same commit as its registration there. */
export const PHONE_COMMANDS = ["listMeetings", "getMeeting", "appInfo"] as const;

/** What the phone can ask of Rust. */
export type PhoneIpc = Pick<Ipc, (typeof PHONE_COMMANDS)[number]>;

/** Every other command's answer on the phone: fixed copy in the app's error shape. */
export const NOT_ON_PHONE: IpcError = {
  kind: "not_on_phone",
  message: "This is not available on the phone yet.",
  retryable: false,
};

/** A whole `Ipc` that reaches `base` only for `PHONE_COMMANDS`: every other command rejects with
 * `NOT_ON_PHONE` and every event subscribes to nothing. The command names come from the
 * generated bindings (only their names are read here). The browser preview wraps the mock with
 * it, so the preview reaches what the phone reaches. */
export function phoneIpc(base: PhoneIpc): Ipc {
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
  return ipc as unknown as Ipc;
}
