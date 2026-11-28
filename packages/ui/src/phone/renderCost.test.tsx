// What the recording screen's polls cost (T10.4h, T9.24's rule): the level, the voice dot and the
// clock change every poll, and render only the recording screen's own leaves, never the shell or
// an open meeting's page. A meeting's page is counted through `headerLine`, which it calls once
// per render; the recording screen's clock through `clock`.
import { act, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";

import * as detailModule from "../detail/detail";
import { SAMPLE_NOW, createMockIpc } from "../ipc";
import { createMockPhoneRecorder } from "../ipc/mockPhoneRecorder";
import { createMockPhoneVault } from "../ipc/mockPhoneVault";
import { phoneIpc } from "../ipc/phone";
import * as liveModule from "../meeting/liveMeeting";
import { recordingIpc } from "../test/recordingIpc";
import { createManualTimer } from "../time";
import { PhoneRoot, RECORD_POLL_MS } from "./PhoneShell";

vi.mock("../detail/detail", async (original) => {
  const real = await original<typeof import("../detail/detail")>();
  return { ...real, headerLine: vi.fn(real.headerLine) };
});
vi.mock("../meeting/liveMeeting", async (original) => {
  const real = await original<typeof import("../meeting/liveMeeting")>();
  return { ...real, clock: vi.fn(real.clock) };
});

const headerSpy = vi.mocked(detailModule.headerLine);
const clockSpy = vi.mocked(liveModule.clock);

describe("phone recording render cost", () => {
  it("phone recording: a poll renders the recording screen's leaves, never an open meeting's page", async () => {
    const timer = createManualTimer(SAMPLE_NOW);
    const { ipc, calls } = recordingIpc(
      phoneIpc(createMockIpc({ now: SAMPLE_NOW }), createMockPhoneVault(), createMockPhoneRecorder({ now: timer.now })),
    );
    const user = userEvent.setup();
    render(<PhoneRoot ipc={ipc} timer={timer} />);
    const nav = () => screen.getByRole("navigation", { name: "Sections" });
    const main = () => screen.getByRole("main");
    await user.click(within(nav()).getByRole("button", { name: "Record" }));
    await within(main()).findByText("Listening");

    // On the recording screen a poll renders the clock (the control that polls are seen).
    clockSpy.mockClear();
    for (let i = 0; i < 5; i++) await act(async () => timer.advance(RECORD_POLL_MS));
    expect(clockSpy.mock.calls.length).toBeGreaterThan(0);

    // Open a meeting while it records.
    await user.click(within(nav()).getByRole("button", { name: "Meetings" }));
    const rows = await within(main()).findAllByRole("button");
    await user.click(rows[1]);
    await screen.findByRole("heading", { name: "TL;DR" });
    const polls = calls.filter((c) => c === "phoneRecording").length;
    headerSpy.mockClear();
    for (let i = 0; i < 10; i++) await act(async () => timer.advance(RECORD_POLL_MS));
    // The recording kept being asked about, and the meeting's page did not render again.
    expect(calls.filter((c) => c === "phoneRecording").length).toBeGreaterThanOrEqual(polls + 5);
    expect(headerSpy).not.toHaveBeenCalled();
  });
});
