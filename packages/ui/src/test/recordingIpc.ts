// An `Ipc` that records the name of every method called on it (T10.2b2): the phone tests use it
// to pin which commands the phone's screens reach.

import type { Ipc } from "../ipc";

/** `base` with each method call's name pushed to `calls` before it runs. */
export function recordingIpc(base: Ipc): { ipc: Ipc; calls: string[] } {
  const calls: string[] = [];
  const ipc = new Proxy(base, {
    get(target, prop, receiver) {
      const value: unknown = Reflect.get(target, prop, receiver);
      if (typeof value !== "function" || typeof prop !== "string") return value;
      return (...args: unknown[]) => {
        calls.push(prop);
        return (value as (...a: unknown[]) => unknown).apply(target, args);
      };
    },
  });
  return { ipc, calls };
}
