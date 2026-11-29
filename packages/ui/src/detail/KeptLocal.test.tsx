// A meeting kept on this computer (T12.13): the start screen's box and the detail's bar, with
// "Allow" behind a confirm.

import { act, cleanup, screen, within } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import { type MockIpcData, ORDER_COPY } from "../ipc";
import { MOCK_STILL_WORKING_COPY } from "../ipc/mock";
import { KEEP_LOCAL_HINT } from "../meeting/MeetingViews";
import { ITEM, OTHER, setup } from "../test/meetingDetail";
import { KEPT_LOCAL_TEXT, allowWriterText } from "./KeptLocal";
import { UNFINISHED_ELSEWHERE_COPY } from "../shell/unfinishedElsewhereCopy";

const claudeCode: MockIpcData["summaries"] = { settings: { writer: "ClaudeCode" } };

describe("keeping a meeting on this computer", () => {
  it("is described the same way on the start screen and the meeting's page, and claims no more", () => {
    // A kept meeting still syncs to the user's other computers and may be summarised by a model
    // there, a summary worker's own model included (T14.51, PRIVACY.md): the writers it skips are
    // named, by the names the Summaries page gives them.
    const said =
      "Its summary is written only by a model running on one of your own computers, never sent to your own server, the Anthropic API, Claude Code or Codex.";
    expect(KEPT_LOCAL_TEXT).toBe(said);
    expect(KEEP_LOCAL_HINT).toBe(`${said} This can only be chosen now.`);
    expect(ORDER_COPY.writers.endpoint_unset.toLowerCase()).toBe("your own server");
    expect(ORDER_COPY.steps.endpoint_anthropic).toBe("Anthropic API");
    expect([ORDER_COPY.writers.claude_code, ORDER_COPY.writers.codex]).toEqual(["Claude Code", "Codex"]);
    for (const text of [KEPT_LOCAL_TEXT, KEEP_LOCAL_HINT]) {
      expect(text).not.toMatch(/elsewhere|online service|on this computer/);
    }
  });

  it("is off on the start screen and follows the box into the started meeting", async () => {
    for (const tick of [false, true]) {
      const { ipc, user, timer } = await setup();
      const nav = await screen.findByRole("navigation");
      await user.click(within(nav).getByRole("button", { name: "New meeting" }));
      const box = screen.getByRole("checkbox", { name: "Keep this meeting on this computer" });
      expect(box).not.toBeChecked();
      expect(screen.getByText(KEEP_LOCAL_HINT)).toBeInTheDocument();
      if (tick) await user.click(box);
      await user.click(screen.getByRole("button", { name: "Start" }));
      await act(async () => {
        timer.advance(0);
      });
      await screen.findByRole("region", { name: "Meeting" });
      const id = (await ipc.listMeetings()).meetings.find((m) => m.state === "Recording")!.id;
      expect((await ipc.getMeeting(id)).kept_local !== null).toBe(tick);
      cleanup();
    }
  });

  // T12.81: the bar shows only where it offers something to do. While the writer is this
  // computer, allowing would change nothing, so there is no bar (and no way back to offer).
  it("shows the bar on a kept meeting only when there is a writer to allow", async () => {
    await setup({ keptLocal: [ITEM.id] });
    await screen.findByText(/TL;DR/);
    expect(screen.queryByText("Kept on this computer")).toBeNull();
    expect(screen.queryByRole("button", { name: /summarise it$/ })).toBeNull();
    cleanup();
    await setup({ keptLocal: [ITEM.id], summaries: claudeCode });
    expect(await screen.findByText("Kept on this computer")).toBeInTheDocument();
    expect(screen.getByText(KEPT_LOCAL_TEXT)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Let Claude Code summarise it" })).toBeInTheDocument();
    expect(document.body.textContent ?? "").not.toMatch(/—|please|!/i);
  });

  it("lets the writer have it only after the confirm, and sends nothing", async () => {
    const { calls, user } = await setup({ keptLocal: [ITEM.id], summaries: claudeCode });
    const allow = await screen.findByRole("button", { name: "Let Claude Code summarise it" });
    // Cancel changes nothing.
    await user.click(allow);
    let dialog = await screen.findByRole("alertdialog");
    expect(within(dialog).getByText(allowWriterText("Claude Code"))).toBeInTheDocument();
    await user.click(within(dialog).getByRole("button", { name: "Cancel" }));
    expect(calls.filter((c) => c[0] === "allowSummaryWriter")).toEqual([]);
    expect(screen.getByText("Kept on this computer")).toBeInTheDocument();
    // Allow: the bar goes, and no summary was asked for.
    await user.click(await screen.findByRole("button", { name: "Let Claude Code summarise it" }));
    dialog = await screen.findByRole("alertdialog");
    await user.click(within(dialog).getByRole("button", { name: "Allow" }));
    await screen.findByRole("heading", { level: 1, name: ITEM.title });
    await act(async () => {});
    expect(screen.queryByText("Kept on this computer")).toBeNull();
    expect(calls.filter((c) => c[0] === "allowSummaryWriter")).toEqual([["allowSummaryWriter", ITEM.id]]);
    expect(calls.filter((c) => c[0] === "resummarise")).toEqual([]);
    // The page stays usable after the dialog closes (tabster's hide pass).
    await act(() => new Promise((r) => setTimeout(r, 400)));
    expect(screen.getByRole("tab", { name: "Summary" })).toBeInTheDocument();
  });

  it("waits to allow the writer while the meeting has not finished on another device (T10.8h)", async () => {
    const away = { ...ITEM, state: "UnfinishedElsewhere" as const, duration_ms: null };
    const { calls, ipc, user } = await setup({ meetings: [away, OTHER], keptLocal: [ITEM.id], summaries: claudeCode });
    const allow = await screen.findByRole("button", { name: "Let Claude Code summarise it" });
    expect(allow).toHaveAttribute("aria-disabled", "true");
    expect(allow).toHaveAccessibleDescription(UNFINISHED_ELSEWHERE_COPY.page);
    await user.click(allow);
    expect(screen.queryByRole("alertdialog")).toBeNull();
    expect(calls.some((c) => c[0] === "allowSummaryWriter")).toBe(false);
    // The mock refuses it as the runtime does, with the page's words.
    await expect(ipc.allowSummaryWriter(ITEM.id)).rejects.toMatchObject({
      error: { kind: "meeting_unfinished_elsewhere", message: UNFINISHED_ELSEWHERE_COPY.refusal },
    });
    expect((await ipc.getMeeting(ITEM.id)).kept_local).not.toBeNull();
  });

  it("refuses the writer while the meeting is still worked on, with the reason", async () => {
    const { calls, ipc, user } = await setup({ keptLocal: [ITEM.id], summaries: claudeCode });
    await ipc.resummarise(ITEM.id);
    await user.click(await screen.findByRole("button", { name: "Let Claude Code summarise it" }));
    const dialog = await screen.findByRole("alertdialog");
    await user.click(within(dialog).getByRole("button", { name: "Allow" }));
    expect(await screen.findByText(MOCK_STILL_WORKING_COPY)).toBeInTheDocument();
    expect(screen.getByText("The meeting could not be changed")).toBeInTheDocument();
    expect(calls.filter((c) => c[0] === "allowSummaryWriter")).toEqual([["allowSummaryWriter", ITEM.id]]);
    expect((await ipc.getMeeting(ITEM.id)).kept_local).not.toBeNull();
    expect(screen.getByText("Kept on this computer")).toBeInTheDocument();
    expect(MOCK_STILL_WORKING_COPY).not.toMatch(/—|please|!/i);
    await act(() => new Promise((r) => setTimeout(r, 400)));
  });

  it("is not shown on a meeting that is not kept", async () => {
    await setup({ keptLocal: [OTHER.id], summaries: claudeCode });
    await screen.findByText(/TL;DR/);
    expect(screen.queryByText("Kept on this computer")).toBeNull();
  });
});
