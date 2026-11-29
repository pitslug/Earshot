import { describe, expect, it } from "vitest";

import { IpcFailure, type JobEvent, type MeetingEvent, MOCK_DELETE_COPY, POST_STEP_MS, createMockIpc } from ".";
import { createManualTimer } from "../time";
import { UNFINISHED_ELSEWHERE_COPY } from "../shell/unfinishedElsewhereCopy";

// T12.38: the mock follows `deletion::ask` and `deletion::delete`, so the preview and the UI tests
// see what the app does.
describe("mock meeting deletion", () => {
  it("refuses while recording, asks to stop the finishing, then stops it and deletes", async () => {
    const timer = createManualTimer(10_000);
    const ipc = createMockIpc({ timer, meetings: [] });
    const events: MeetingEvent[] = [];
    await ipc.onMeetingEvent((e) => events.push(e));
    const id = await ipc.startMeeting("InRoom", "", false);
    expect(await ipc.meetingDeletion(id)).toBe("Recording");
    await expect(ipc.deleteMeeting(id, true)).rejects.toMatchObject({
      error: { kind: "meeting_recording", message: MOCK_DELETE_COPY.recording },
    });
    await ipc.stopMeeting();
    timer.advance(POST_STEP_MS);
    expect(await ipc.meetingDeletion(id)).toBe("StopsFinishing");
    const refused = await ipc.deleteMeeting(id).catch((e: unknown) => e);
    expect(refused).toBeInstanceOf(IpcFailure);
    expect((refused as IpcFailure).error).toMatchObject({ kind: "meeting_finishing", retryable: true });
    expect((await ipc.listMeetings()).meetings.map((m) => m.id)).toEqual([id]);

    await ipc.deleteMeeting(id, true);
    expect((await ipc.listMeetings()).meetings).toEqual([]);
    // Its one summary event says the work was stopped, and nothing follows it.
    const summaries = events.filter((e) => e.type === "Summary");
    expect(summaries).toEqual([{ type: "Summary", meeting: id, result: { kind: "PostCancelled" } }]);
    timer.advance(20 * POST_STEP_MS);
    expect(events.filter((e) => e.type === "Summary")).toHaveLength(1);
  });

  it("names a job running on the meeting, then stops it and deletes (T12.41)", async () => {
    const timer = createManualTimer(10_000);
    const ipc = createMockIpc({ timer });
    const jobEvents: JobEvent[] = [];
    await ipc.onJobEvent((e) => jobEvents.push(e));
    const [first] = (await ipc.listMeetings()).meetings;
    await ipc.resummarise(first.id);
    expect(await ipc.meetingDeletion(first.id)).toBe("Resummarising");
    await expect(ipc.deleteMeeting(first.id)).rejects.toMatchObject({
      error: { kind: "meeting_job", message: MOCK_DELETE_COPY.resummarising, retryable: true },
    });
    expect(jobEvents).toEqual([]);
    await ipc.deleteMeeting(first.id, true);
    expect((await ipc.listMeetings()).meetings.map((m) => m.id)).not.toContain(first.id);
    expect(jobEvents).toEqual([{ type: "Cancelled", meeting: first.id, job: "Resummarise" }]);
    // The cancelled job's own ending never comes.
    timer.advance(20 * POST_STEP_MS);
    expect(jobEvents).toHaveLength(1);
  });

  it("keeps a meeting not finished on another device: no deletion, no folder move, no job (T10.8h)", async () => {
    const ipc = createMockIpc({ now: 10_000 });
    const [first, ...rest] = (await ipc.listMeetings()).meetings;
    const away = { ...first, state: "UnfinishedElsewhere" as const, duration_ms: null };
    const mock = createMockIpc({ now: 10_000, meetings: [away, ...rest] });
    expect(await mock.meetingDeletion(away.id)).toBe("UnfinishedElsewhere");
    for (const stop of [false, true]) {
      await expect(mock.deleteMeeting(away.id, stop)).rejects.toMatchObject({
        error: { kind: "meeting_unfinished_elsewhere", message: MOCK_DELETE_COPY.unfinished_elsewhere },
      });
    }
    const folder = await mock.createFolder("Invented folder");
    // Edits it locks answer with the page's words as a sentence, never "being recorded".
    const refused = { error: { kind: "meeting_unfinished_elsewhere", message: UNFINISHED_ELSEWHERE_COPY.refusal } };
    expect(UNFINISHED_ELSEWHERE_COPY.refusal).toBe(`${UNFINISHED_ELSEWHERE_COPY.page}.`);
    await expect(mock.moveToFolder(away.id, folder)).rejects.toMatchObject(refused);
    await expect(mock.retranscribe(away.id)).rejects.toMatchObject(refused);
    await expect(mock.resummarise(away.id)).rejects.toMatchObject(refused);
    await expect(mock.renameMeeting(away.id, "Invented title")).rejects.toMatchObject(refused);
    await expect(mock.allowSummaryWriter(away.id)).rejects.toMatchObject(refused);
    expect((await mock.listMeetings()).meetings.map((m) => m.id)).toContain(away.id);
    // Control: another meeting goes.
    expect(await mock.meetingDeletion(rest[0].id)).toBe("Free");
  });

  it("cancels a job with one Cancelled event, and a cancel without a job does nothing", async () => {
    const timer = createManualTimer(10_000);
    const ipc = createMockIpc({ timer });
    const jobEvents: JobEvent[] = [];
    await ipc.onJobEvent((e) => jobEvents.push(e));
    const [first] = (await ipc.listMeetings()).meetings;
    await ipc.cancelJob(first.id);
    expect(jobEvents).toEqual([]);
    await ipc.retranscribe(first.id);
    timer.advance(POST_STEP_MS);
    await ipc.cancelJob(first.id);
    await ipc.cancelJob(first.id);
    timer.advance(20 * POST_STEP_MS);
    expect(jobEvents.filter((e) => e.type !== "Progress")).toEqual([
      { type: "Cancelled", meeting: first.id, job: "Retranscribe" },
    ]);
    expect(await ipc.meetingDeletion(first.id)).toBe("Free");
  });
});
