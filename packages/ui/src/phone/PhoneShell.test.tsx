// The phone's screens (T10.2b2): bottom tabs Meetings | Record | Settings, the meeting list and a
// meeting's read-only Summary and Transcript, over only the commands `earshot-android` registers.
import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";

import {
  type Ipc,
  IpcFailure,
  type MeetingListItem,
  SAMPLE_NOW,
  createMockIpc,
  sampleMeetings,
} from "../ipc";
import { NOT_ON_PHONE, PHONE_COMMANDS, phoneIpc } from "../ipc/phone";
import { ReadOnlySummary } from "../detail/MeetingDetailView";
import { DAY_CHECK_MS } from "../meeting/hooks";
import { secondaryLine } from "../shell/meetings";
import { CRASH_COPY } from "../shell/RootErrorBoundary";
import { recordingIpc } from "../test/recordingIpc";
import { EarshotThemeProvider } from "../theme/EarshotThemeProvider";
import { type ManualTimer, createManualTimer } from "../time";
import { PHONE_ABOUT, PhoneErrorBoundary, PhoneRoot, RECORD_COMING } from "./PhoneShell";

/** The phone's app as `main.tsx` renders it, over `base` behind the phone's allow-list, with
 * every call the screens make recorded (refused ones included). */
function renderPhone(base: Ipc = createMockIpc({ now: SAMPLE_NOW }), timer: ManualTimer = createManualTimer(SAMPLE_NOW)) {
  const { ipc, calls } = recordingIpc(phoneIpc(base));
  const user = userEvent.setup();
  render(<PhoneRoot ipc={ipc} timer={timer} />);
  return { calls, user, timer };
}

/** A refusal the user can retry. */
const BUSY = { kind: "busy", message: "The meeting is busy. Try again in a moment.", retryable: true };

/** `base` with its `getMeeting` refused once, `BUSY`, then answered. */
function failingOnce(base: Ipc): Ipc {
  let failed = false;
  return {
    ...base,
    getMeeting: (meeting) => {
      if (failed) return base.getMeeting(meeting);
      failed = true;
      return Promise.reject(new IpcFailure(BUSY));
    },
  };
}

/** Local midnight-based times, so the expected lines do not depend on the time zone. */
const at = (month: number, day: number, h: number, m: number) => new Date(2026, month, day, h, m).getTime();

/** What the page's style sheets give `el` and its `::after`: the link's min-width and display,
 * the pseudo-element's position and size. */
function hitArea(el: Element): {
  minWidth: string;
  display: string;
  afterPosition: string;
  afterWidth: string;
  afterHeight: string;
} {
  const out = { minWidth: "", display: "", afterPosition: "", afterWidth: "", afterHeight: "" };
  for (const sheet of Array.from(document.styleSheets)) {
    for (const rule of Array.from(sheet.cssRules)) {
      if (!(rule instanceof CSSStyleRule)) continue;
      for (const selector of rule.selectorText.split(",").map((s) => s.trim())) {
        const after = selector.endsWith("::after");
        const base = after ? selector.slice(0, -"::after".length) : selector;
        let matches = false;
        try {
          matches = el.matches(base);
        } catch {
          continue;
        }
        if (!matches) continue;
        const s = rule.style;
        if (after) {
          if (s.position !== "") out.afterPosition = s.position;
          if (s.width !== "") out.afterWidth = s.width;
          if (s.height !== "") out.afterHeight = s.height;
        } else {
          if (s.minWidth !== "") out.minWidth = s.minWidth;
          if (s.display !== "") out.display = s.display;
        }
      }
    }
  }
  return out;
}

const nav = () => screen.getByRole("navigation", { name: "Sections" });
const main = () => screen.getByRole("main");

/** Waits for the meeting list's first read. */
async function listLoaded() {
  await waitFor(() => expect(screen.queryByRole("progressbar", { name: "Loading meetings" })).toBeNull());
}

/** Every state the desktop's list names, on meetings with a new summary too, at fixed local
 * times, with the line the phone shows for each. */
function busyMeetings(): [MeetingListItem, string][] {
  const [a, b, c, d] = sampleMeetings(SAMPLE_NOW);
  return [
    [{ ...a, started_at_ms: at(10, 2, 9, 5), state: "Recording", duration_ms: null, new_summary: true }, "2 Nov 2026 09:05"],
    [
      { ...b, started_at_ms: at(10, 2, 8, 0), duration_ms: 34 * 60_000, state: "Processing", summary_elsewhere: true },
      "2 Nov 2026 08:00 · 34 min",
    ],
    [{ ...c, started_at_ms: at(10, 1, 17, 30), state: "Interrupted", duration_ms: null }, "1 Nov 2026 17:30"],
    [
      { ...d, started_at_ms: at(9, 25, 21, 35), duration_ms: 95 * 60_000, state: "Unprocessed", new_summary: true },
      "25 Oct 2026 21:35 · 95 min",
    ],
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
    const cases = busyMeetings();
    const meetings = cases.map(([m]) => m);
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
    const lines = within(main())
      .getAllByRole("button")
      .map((b) => b.lastElementChild?.textContent);
    expect(lines).toEqual(cases.map(([, line]) => line));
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

  it("phone shell: a meeting that cannot be read says so and reads again on Try again", async () => {
    const { user } = renderPhone(failingOnce(createMockIpc({ now: SAMPLE_NOW })));
    await listLoaded();
    await user.click(within(main()).getAllByRole("button")[1]);
    expect(await within(main()).findByText(BUSY.message)).toBeInTheDocument();
    expect(screen.queryByRole("heading", { name: "TL;DR" })).toBeNull();
    await user.click(within(main()).getByRole("button", { name: "Try again" }));
    expect(await screen.findByRole("heading", { name: "TL;DR" })).toBeInTheDocument();
    expect(within(main()).queryByText(BUSY.message)).toBeNull();
  });

  it("phone shell: a tab picked by hand forgets the last citation", async () => {
    const { user } = renderPhone();
    await listLoaded();
    await user.click(within(main()).getAllByRole("button")[1]);
    await screen.findByRole("heading", { name: "TL;DR" });
    await user.click(screen.getAllByRole("button", { name: /^Show line \d+ in the transcript$/ })[0]);
    const cited = () =>
      within(screen.getByRole("table", { name: "Transcript" }))
        .getAllByRole("row")
        .filter((r) => r.getAttribute("aria-current") === "true");
    expect(cited()).toHaveLength(1);
    await user.click(screen.getByRole("tab", { name: "Summary" }));
    await user.click(screen.getByRole("tab", { name: "Transcript" }));
    expect(cited()).toEqual([]);
  });

  it("phone shell: the list's Today moves at midnight while the list is open", async () => {
    const meeting = { ...sampleMeetings(SAMPLE_NOW)[1], started_at_ms: at(10, 2, 22, 0) };
    const { timer } = renderPhone(createMockIpc({ meetings: [meeting] }), createManualTimer(at(10, 2, 23, 58)));
    await listLoaded();
    expect(within(main()).getByRole("heading", { level: 2, name: "Today" })).toBeInTheDocument();
    act(() => timer.advance(3 * DAY_CHECK_MS));
    expect(within(main()).getByRole("heading", { level: 2, name: "Yesterday" })).toBeInTheDocument();
    expect(within(main()).queryByRole("heading", { level: 2, name: "Today" })).toBeNull();
  });

  it("phone shell: citations get a 48 px touch target on the phone only", async () => {
    const { user } = renderPhone();
    await listLoaded();
    await user.click(within(main()).getAllByRole("button")[1]);
    await screen.findByRole("heading", { name: "TL;DR" });
    const cite = screen.getAllByRole("button", { name: /^Show line \d+ in the transcript$/ })[0];
    // A 48 x 48 area that takes no room: the link itself keeps its inline width (Fluent's own
    // `display: inline`, no min-width).
    const area = hitArea(cite);
    expect(area).toEqual({
      minWidth: "",
      display: area.display,
      afterPosition: "absolute",
      afterWidth: "48px",
      afterHeight: "48px",
    });
    expect(["", "inline"]).toContain(area.display);
    // The same summary outside the phone keeps the desktop's citation.
    const d = await createMockIpc({ now: SAMPLE_NOW }).getMeeting(sampleMeetings(SAMPLE_NOW)[1].id);
    const { container } = render(
      <EarshotThemeProvider>
        <ReadOnlySummary detail={d} onCite={() => {}} />
      </EarshotThemeProvider>,
    );
    const desktop = within(container).getAllByRole("button", { name: /^Show line \d+ in the transcript$/ })[0];
    expect(hitArea(desktop)).toMatchObject({ minWidth: "", afterPosition: "", afterWidth: "", afterHeight: "" });
  });

  it("phone shell: a screen that throws leaves the fixed words and Reload, calling nothing", async () => {
    const quiet = vi.spyOn(console, "error").mockImplementation(() => {});
    try {
      const { ipc, calls } = recordingIpc(phoneIpc(createMockIpc()));
      const Throws = (): never => {
        throw new Error("a screen that throws");
      };
      render(
        <PhoneRoot ipc={ipc}>
          <Throws />
        </PhoneRoot>,
      );
      expect(screen.getByRole("heading", { name: CRASH_COPY.title })).toBeInTheDocument();
      expect(screen.getByText(CRASH_COPY.body)).toBeInTheDocument();
      expect(screen.queryByText("a screen that throws")).toBeNull();
      expect(screen.getAllByRole("button").map((b) => b.textContent)).toEqual([CRASH_COPY.reload]);
      expect(calls).toEqual([]);
    } finally {
      quiet.mockRestore();
    }
  });

  it("phone shell: the boundary's Reload reloads", async () => {
    const quiet = vi.spyOn(console, "error").mockImplementation(() => {});
    try {
      const reload = vi.fn();
      const Throws = (): never => {
        throw new Error("a screen that throws");
      };
      render(
        <EarshotThemeProvider>
          <PhoneErrorBoundary onReload={reload}>
            <Throws />
          </PhoneErrorBoundary>
        </EarshotThemeProvider>,
      );
      await userEvent.setup().click(screen.getByRole("button", { name: CRASH_COPY.reload }));
      expect(reload).toHaveBeenCalledTimes(1);
    } finally {
      quiet.mockRestore();
    }
  });

  it("phone shell: a tour of every screen calls only the commands the phone registers", async () => {
    // Its first meeting read is refused, so the tour walks a failed read and Try again too.
    const { calls, user } = renderPhone(failingOnce(createMockIpc({ now: SAMPLE_NOW })));
    await listLoaded();
    // The second sample meeting has a summary (the newest is still being processed).
    await user.click(within(main()).getAllByRole("button")[1]);
    await within(main()).findByText(BUSY.message);
    await user.click(within(main()).getByRole("button", { name: "Try again" }));
    await screen.findByRole("heading", { name: "TL;DR" });
    await user.click(screen.getAllByRole("button", { name: /^Show line \d+ in the transcript$/ })[0]);
    expect(screen.getByRole("tab", { name: "Transcript" })).toHaveAttribute("aria-selected", "true");
    await user.click(screen.getByRole("tab", { name: "Summary" }));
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
