// T12.38: the UI's one copy of the deletion refusals (`deleteCopy.ts`, read by the delete
// question and the mock) says what `deletion.rs` says, pinned to one table
// (`fixtures/ui/delete_copy_cases.json`, also run by the desktop's Rust tests).

import { describe, expect, it } from "vitest";

import table from "../../../../fixtures/ui/delete_copy_cases.json";
import { MOCK_DELETE_COPY } from "../ipc";
import { DELETE_COPY } from "./deleteCopy";
import { deleteQuestion, stopsWork } from "./deleteQuestion";

describe("delete question copy", () => {
  it("is the shared table, word for word", () => {
    const { _comment: _, ...copy } = table;
    expect(DELETE_COPY).toEqual(copy);
    expect(MOCK_DELETE_COPY).toBe(DELETE_COPY);
  });

  it("says why a meeting cannot be deleted now in the app's words", () => {
    expect(deleteQuestion("Recording")).toEqual({ text: table.recording, confirm: null });
    expect(deleteQuestion("NeedsRestart")).toEqual({ text: table.needs_restart, confirm: null });
    // T10.8h: a meeting not finished on another device, in the owner's words.
    expect(deleteQuestion("UnfinishedElsewhere")).toEqual({ text: table.unfinished_elsewhere, confirm: null });
    // T10.8t: the owner's words, pinned verbatim, with "Delete" and "Keep".
    const stuck = { confirm: "Delete", cancel: "Keep" };
    expect(deleteQuestion("StuckRemoved")).toEqual({
      text: "The device that recorded this meeting was removed from sync, so it can't finish here. If you delete it here, it is also deleted on that device if it rejoins sync, recording included. Delete it?",
      ...stuck,
    });
    expect(deleteQuestion("StuckNotSeen")).toEqual({
      text: "The device that recorded this meeting hasn't synced for over a week. If you delete it here, it is also deleted on that device the next time it syncs, recording included. Delete it?",
      ...stuck,
    });
    expect(deleteQuestion("StuckSyncOff")).toEqual({
      text: "Sync is off, so this meeting can't finish here. If you delete it and turn sync on again, it is also deleted on the device that recorded it, recording included. Delete it?",
      ...stuck,
    });
    expect(table.stuck_delete).toBe("Delete");
    expect(table.stuck_keep).toBe("Keep");
    expect(table.unfinished_elsewhere).toBe(
      "This meeting is still being recorded on another device. Delete it there, or after it finishes.",
    );
    expect(deleteQuestion("Free").confirm).toBe("Delete meeting");
    expect(deleteQuestion("StopsFinishing").confirm).toBe("Stop and delete");
  });

  it("offers to stop a job and delete, as it does for the meeting's finishing (T12.41)", () => {
    expect(deleteQuestion("Retranscribing")).toEqual({
      text: expect.stringMatching(/^Earshot is transcribing this meeting again\. Deleting the meeting stops that work first/),
      confirm: "Stop and delete",
    });
    expect(deleteQuestion("Resummarising")).toEqual({
      text: expect.stringMatching(/^Earshot is writing a new summary of this meeting\. Deleting the meeting stops that work first/),
      confirm: "Stop and delete",
    });
    const all = ["Free", "StopsFinishing", "Recording", "Retranscribing", "Resummarising", "NeedsRestart", "UnfinishedElsewhere", "StuckRemoved", "StuckNotSeen", "StuckSyncOff"] as const;
    expect(all.filter(stopsWork)).toEqual(["StopsFinishing", "Retranscribing", "Resummarising"]);
  });

  it("uses no em dash and no run of spaces", () => {
    const all = (["Free", "StopsFinishing", "Recording", "Retranscribing", "Resummarising", "NeedsRestart", "UnfinishedElsewhere", "StuckRemoved", "StuckNotSeen", "StuckSyncOff"] as const)
      .map((a) => deleteQuestion(a).text)
      .concat(Object.values(DELETE_COPY));
    for (const text of all) {
      expect(text).not.toMatch(/—|  /);
    }
  });
});
