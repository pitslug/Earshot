// The read-only summary and transcript (T10.2b2): the desktop's own Summary and Transcript tab
// pieces with every way to change a meeting left out, for the phone. Each absence is checked
// against the desktop's editable detail of the same meeting, which shows it.
import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";

import { type MeetingDetail, createMockIpc, withUnknownLine } from "../ipc";
import { ITEM, setup } from "../test/meetingDetail";
import { EarshotThemeProvider } from "../theme/EarshotThemeProvider";
import { ReadOnlySummary, ReadOnlyTranscript } from "./MeetingDetailView";

/** The sample meeting's detail as the mock answers it: a final transcript and a summary, with
 * line 3 left with an unknown speaker (whose Choose menu is an edit). */
async function detailOf(): Promise<MeetingDetail> {
  const d = await createMockIpc({ meetings: [ITEM] }).getMeeting(ITEM.id);
  return { ...withUnknownLine(d, 2), can_undo_summary: true };
}

/** Every control the editable pieces offer for changing a summary or a line, by its name. */
const EDIT_CONTROLS = [/^Edit /, /^More actions for line/, /^Choose who said line/, "Switch to previous summary"];

function editControls(): HTMLElement[] {
  return screen.queryAllByRole("button").filter((el) => {
    const name = el.getAttribute("aria-label") ?? el.textContent ?? "";
    return EDIT_CONTROLS.some((c) => (typeof c === "string" ? name === c : c.test(name)));
  });
}

describe("read-only detail", () => {
  it("read-only detail: the editable desktop pieces show the edit controls (positive control)", async () => {
    const d = await detailOf();
    const user = userEvent.setup();
    await setup({ meetings: [ITEM], details: { [ITEM.id]: d } });
    await screen.findByRole("heading", { name: "TL;DR" });
    // Summary: edit icons and the previous summary.
    expect(screen.getAllByRole("button", { name: /^Edit TL;DR/ }).length).toBeGreaterThan(0);
    expect(screen.getByText("Switch to previous summary")).toBeInTheDocument();
    await user.click(screen.getByRole("tab", { name: "Transcript" }));
    const table = await screen.findByRole("table", { name: "Transcript" });
    expect(within(table).getByRole("button", { name: "Edit line 1" })).toBeInTheDocument();
    expect(within(table).getByRole("button", { name: "More actions for line 1" })).toBeInTheDocument();
    expect(within(table).getByRole("button", { name: "Choose who said line 3" })).toBeInTheDocument();
    // Word marks: a final line's words are their own elements.
    expect(table.querySelector("[data-dictionary-word]")).not.toBeNull();
  });

  it("read-only detail: the summary has no edit icons and no previous summary, citations still lead on", async () => {
    const d = await detailOf();
    const cited: string[] = [];
    render(
      <EarshotThemeProvider>
        <ReadOnlySummary detail={d} onCite={(c) => cited.push(c.segment_id)} />
      </EarshotThemeProvider>,
    );
    expect(screen.getByRole("heading", { name: "TL;DR" })).toBeInTheDocument();
    expect(screen.getByText(d.summary?.tldr ?? "")).toBeInTheDocument();
    expect(editControls()).toEqual([]);
    // A citation is reading, not editing: it still shows its line (a Fluent Link with no address
    // is a button).
    const cite = screen.getAllByRole("button", { name: /^Show line \d+ in the transcript$/ })[0];
    await userEvent.setup().click(cite);
    expect(cited).toHaveLength(1);
  });

  it("read-only detail: the transcript has no edit buttons, line menus or word marks", async () => {
    const d = await detailOf();
    render(
      <EarshotThemeProvider>
        <ReadOnlyTranscript detail={d} cited={null} rowRef={() => {}} />
      </EarshotThemeProvider>,
    );
    const table = screen.getByRole("table", { name: "Transcript" });
    expect(within(table).getAllByRole("row")).toHaveLength(d.transcript.length);
    // Every line's words and speaker are there.
    expect(within(table).getByText(d.transcript[0].text)).toBeInTheDocument();
    expect(editControls()).toEqual([]);
    expect(within(table).queryAllByRole("button")).toEqual([]);
    expect(table.querySelector("[data-dictionary-word]")).toBeNull();
    expect(table.querySelector("[data-line-control]")).toBeNull();
  });

  it("read-only detail: a cited line is marked", async () => {
    const d = await detailOf();
    const id = d.transcript[1].segment_id;
    render(
      <EarshotThemeProvider>
        <ReadOnlyTranscript detail={d} cited={id} rowRef={() => {}} />
      </EarshotThemeProvider>,
    );
    const rows = within(screen.getByRole("table", { name: "Transcript" })).getAllByRole("row");
    expect(rows[1]).toHaveAttribute("aria-current", "true");
    expect(rows[0]).not.toHaveAttribute("aria-current");
  });
});

