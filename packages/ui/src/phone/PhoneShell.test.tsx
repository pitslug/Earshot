// The phone's screens (T10.2b2): bottom tabs Meetings | Record | Settings, the meeting list and a
// meeting's read-only Summary and Transcript, over only the commands `earshot-android` registers.
import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";

import {
  type Ipc,
  IpcFailure,
  type MeetingListItem,
  SAMPLE_NOW,
  createMockIpc,
  sampleMeetings,
} from "../ipc";
import { NOT_ON_PHONE, PHONE_COMMANDS, phoneIpc } from "../ipc/phone";
import { secondaryLine } from "../shell/meetings";
import { recordingIpc } from "../test/recordingIpc";
import { PHONE_ABOUT, PhoneRoot, RECORD_COMING, phoneLine } from "./PhoneShell";

/** The phone's app as `main.tsx` renders it, over `base` behind the phone's allow-list, with
 * every call the screens make recorded (refused ones included). */
function renderPhone(base: Ipc = createMockIpc({ now: SAMPLE_NOW })) {
  const { ipc, calls } = recordingIpc(phoneIpc(base));
  const user = userEvent.setup();
  render(<PhoneRoot ipc={ipc} now={() => SAMPLE_NOW} />);
  return { calls, user };
}

const nav = () => screen.getByRole("navigation", { name: "Sections" });
const main = () => screen.getByRole("main");

/** Waits for the meeting list's first read. */
async function listLoaded() {
  await waitFor(() => expect(screen.queryByRole("progressbar", { name: "Loading meetings" })).toBeNull());
}

/** Every state the desktop's list names, on meetings with a new summary too. */
function busyMeetings(): MeetingListItem[] {
  const [a, b, c, d] = sampleMeetings(SAMPLE_NOW);
  return [
    { ...a, state: "Recording", duration_ms: null, new_summary: true },
    { ...b, state: "Processing", summary_elsewhere: true },
    { ...c, state: "Interrupted", duration_ms: null },
    { ...d, state: "Unprocessed", new_summary: true },
  ];
}

describe("phone shell", () => {
  it("phone shell: the tabs are Meetings, Record and Settings, Record in the middle", async () => {
    renderPhone();
    const tabs = within(nav()).getAllByRole("button");
    expect(tabs.map((t) => t.textContent)).toEqual(["Meetings", "Record", "Settings"]);
    expect(tabs[0]).toHaveAttribute("aria-current", "page");
    await listLoaded();
  });

  it("phone shell: the list is grouped by day, newest first, as the desktop groups it", async () => {
    renderPhone();
    await listLoaded();
    const groups = within(main()).getAllByRole("list");
    expect(groups.length).toBeGreaterThan(1);
    const titles = within(main())
      .getAllByRole("button")
      .map((b) => b.getAttribute("data-meeting"));
    expect(titles).toEqual(sampleMeetings(SAMPLE_NOW).map((m) => m.id));
    expect(within(main()).getByRole("heading", { level: 2, name: "Today" })).toBeInTheDocument();
  });

  it("phone shell: a row shows its time and length only, never a work state", async () => {
    const meetings = busyMeetings();
    // Positive control: the desktop's line names each state.
    expect(meetings.map((m) => secondaryLine(m)).join(" ")).toMatch(
      /Recording\.\.\..*(Finishing|Summary).*Interrupted.*Draft transcript/,
    );
    renderPhone(createMockIpc({ now: SAMPLE_NOW, meetings }));
    await listLoaded();
    const text = main().textContent ?? "";
    for (const word of ["Recording", "Finishing", "Interrupted", "Draft transcript", "New summary", "Waiting"]) {
      expect(text).not.toContain(word);
    }
    for (const m of meetings) {
      expect(within(main()).getByText(phoneLine(m))).toBeInTheDocument();
      expect(phoneLine(m)).toBe(secondaryLine({ ...m, state: "Ready", new_summary: false, summary_elsewhere: false }));
    }
  });

  it("phone shell: a meeting opens read-only, its citation leads to the transcript, Back returns", async () => {
    const { user } = renderPhone();
    await listLoaded();
    const first = sampleMeetings(SAMPLE_NOW)[1];
    await user.click(within(main()).getByRole("button", { name: new RegExp(`^${first.title}`) }));
    expect(await screen.findByRole("heading", { level: 1, name: first.title })).toBeInTheDocument();
    expect(await screen.findByRole("heading", { name: "TL;DR" })).toBeInTheDocument();
    // Nothing to change on the phone.
    expect(screen.queryAllByRole("button", { name: /^Edit / })).toEqual([]);
    expect(screen.queryByRole("button", { name: /Re-summarise|Export|Speakers|Find/ })).toBeNull();

    await user.click(screen.getAllByRole("button", { name: /^Show line \d+ in the transcript$/ })[0]);
    expect(screen.getByRole("tab", { name: "Transcript" })).toHaveAttribute("aria-selected", "true");
    const table = screen.getByRole("table", { name: "Transcript" });
    expect(within(table).getAllByRole("row").some((r) => r.getAttribute("aria-current") === "true")).toBe(true);
    expect(within(table).queryAllByRole("button")).toEqual([]);

    await user.click(screen.getByRole("button", { name: "Back to meetings" }));
    expect(await screen.findByRole("heading", { level: 1, name: "Meetings" })).toBeInTheDocument();
  });

  it("phone shell: Record says recording is coming and offers nothing to press", async () => {
    const { user } = renderPhone();
    await listLoaded();
    await user.click(within(nav()).getByRole("button", { name: "Record" }));
    expect(within(nav()).getByRole("button", { name: "Record" })).toHaveAttribute("aria-current", "page");
    expect(within(main()).getByText(RECORD_COMING)).toBeInTheDocument();
    expect(within(main()).queryAllByRole("button")).toEqual([]);
  });

  it("phone shell: Settings chooses the theme and says what this build is", async () => {
    const { user } = renderPhone();
    await listLoaded();
    await user.click(within(nav()).getByRole("button", { name: "Settings" }));
    expect(within(main()).getByText(PHONE_ABOUT)).toBeInTheDocument();
    await user.click(within(main()).getByRole("radio", { name: "Dark" }));
    expect(document.documentElement.dataset.theme).toBe("dark");
    await user.click(within(main()).getByRole("radio", { name: "Light" }));
    expect(document.documentElement.dataset.theme).toBe("light");
  });

  it("phone shell: a list that cannot be read says so and reads again on Try again", async () => {
    const base = createMockIpc({ now: SAMPLE_NOW });
    let fail = true;
    const failing: Ipc = {
      ...base,
      listMeetings: () => (fail ? Promise.reject(new IpcFailure(NOT_ON_PHONE)) : base.listMeetings()),
    };
    const { user } = renderPhone(failing);
    expect(await within(main()).findByText(NOT_ON_PHONE.message)).toBeInTheDocument();
    fail = false;
    await user.click(within(main()).getByRole("button", { name: "Try again" }));
    await listLoaded();
    expect(within(main()).getAllByRole("list").length).toBeGreaterThan(0);
  });

  it("phone shell: a tour of every screen calls only the commands the phone registers", async () => {
    const { calls, user } = renderPhone();
    await listLoaded();
    // The second sample meeting has a summary (the newest is still being processed).
    await user.click(within(main()).getAllByRole("button")[1]);
    await screen.findByRole("heading", { name: "TL;DR" });
    await user.click(screen.getByRole("tab", { name: "Transcript" }));
    await user.click(screen.getByRole("tab", { name: "Summary" }));
    await user.click(screen.getByRole("button", { name: "Back to meetings" }));
    await listLoaded();
    await user.click(within(nav()).getByRole("button", { name: "Record" }));
    await user.click(within(nav()).getByRole("button", { name: "Settings" }));
    await user.click(within(main()).getByRole("radio", { name: "Dark" }));
    await user.click(within(nav()).getByRole("button", { name: "Meetings" }));
    await listLoaded();
    expect(new Set(calls)).toEqual(new Set(PHONE_COMMANDS));
  });
});
