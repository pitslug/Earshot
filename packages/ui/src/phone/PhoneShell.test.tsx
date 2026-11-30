// The phone's screens (T10.2b2): bottom tabs Meetings | Record | Settings, the meeting list and a
// meeting's read-only Summary and Transcript, over only the commands `earshot-android` registers.
import { act, cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { webLightTheme } from "@fluentui/react-components";
import phoneShellSource from "./PhoneShell.tsx?raw";
import speakersPanelSource from "../detail/SpeakersPanel.tsx?raw";
import reexportQuestionSource from "../detail/ReexportQuestion.tsx?raw";
import { describe, expect, it, vi } from "vitest";

import {
  type Ipc,
  IpcFailure,
  type MeetingListItem,
  SAMPLE_NOW,
  createMockIpc,
  sampleMeetings,
} from "../ipc";
import {
  NOT_ON_PHONE,
  PHONE_COMMANDS,
  PHONE_EVENTS,
  type PhoneAboutIpc,
  type PhoneFinishIpc,
  type PhoneFinishView,
  type PhoneModelsIpc,
  type PhoneRecordingIpc,
  type PhoneRecordingState,
  type PhoneRecordingView,
  type PhoneRecoveryIpc,
  type PhoneSummariesIpc,
  type PhoneVaultIpc,
  phoneIpc,
} from "../ipc/phone";
import { ORDER_COPY } from "../ipc/summaryOrder";
import { MOCK_PICKED_FOLDER, createMockPhoneVault, mockNotePath } from "../ipc/mockPhoneVault";
import { createMockPhoneRecorder } from "../ipc/mockPhoneRecorder";
import { createMockPhoneModels } from "../ipc/mockPhoneModels";
import { MOCK_NOTICES, createMockPhoneAbout } from "../ipc/mockPhoneAbout";
import { MOCK_FINISH_MS, createMockPhoneFinish } from "../ipc/mockPhoneFinish";
import { createMockPhoneRecovery } from "../ipc/mockPhoneRecovery";
import { createMockPhoneSummaries } from "../ipc/mockPhoneSummaries";
import { MOCK_SYNC_CODE } from "../ipc/mockSync";
import { MOCK_REPAIR_STEP_MS } from "../ipc/mockDamage";
import { DAMAGED_COPY, PHONE_DAMAGED_COPY } from "../ipc/damagedCopy";
import { REEXPORT_COPY } from "../detail/reexportCopy";
import { RECORDED_ELSEWHERE_COPY } from "../detail/recordedElsewhereCopy";
import { choiceName, exportedText } from "../detail/detail";
import { TABSTER_HIDE_PASS_MS } from "../test/meetingDetail";
import { ReadOnlySummary } from "../detail/MeetingDetailView";
import { DAY_CHECK_MS } from "../meeting/hooks";
import { secondaryLine } from "../shell/meetings";
import { UNFINISHED_ELSEWHERE_COPY } from "../shell/unfinishedElsewhereCopy";
import { CRASH_COPY } from "../shell/RootErrorBoundary";
import { listLoaded as sharedListLoaded, untilShown } from "../test/app";
import { recordingIpc } from "../test/recordingIpc";
import { EarshotThemeProvider } from "../theme/EarshotThemeProvider";
import { setWindowWatched } from "../test/windowWatched";
import { type ManualTimer, createManualTimer } from "../time";
import { SAMPLE_SPEAKERS, sampleDetail, samplePersons } from "../ipc/mockDetail";
import { VOICE_SAMPLE_COPY, savedVoiceText } from "../detail/voiceSampleCopy";
import { SPEAKERS_LOCKED_NOTE, ownNameHint } from "../detail/SpeakersPanel";
import {
  type BackButton,
  CIRCLE_RISE,
  CIRCLE_SIZE,
  PHONE_ABOUT,
  PHONE_EXPORT,
  PHONE_FINISH,
  PHONE_FINISHING,
  PHONE_FINISH_INTRO,
  PHONE_KEPT_LOCAL,
  PHONE_NOTICES,
  PHONE_NOTICES_INTRO,
  PHONE_STALE_NAMES,
  PHONE_STALE_TRANSCRIPT,
  PHONE_SYNC,
  PHONE_VAULT_CHOOSE,
  PHONE_VAULT_CLEAR,
  PHONE_VAULT_INTRO,
  PHONE_VAULT_LOST,
  PHONE_VAULT_NONE,
  PhoneErrorBoundary,
  PhoneRoot,
  RECORD_AGAIN,
  RECORD_KEPT,
  RECORD_POLL_MS,
  FINISHING_POLL_MS,
  noteMeetingLine,
  phoneLine,
  RECORD_STARTING,
  RECORD_STOPPED,
  vaultFolderLine,
} from "./PhoneShell";

/** The phone's app as `main.tsx` renders it, over `base` behind the phone's allow-list, with
 * every call the screens make recorded (refused ones included). */
function renderPhone(
  base: Ipc = createMockIpc({ now: SAMPLE_NOW }),
  timer: ManualTimer = createManualTimer(SAMPLE_NOW),
  props: {
    backButton?: BackButton;
    vault?: PhoneVaultIpc;
    recorder?: PhoneRecordingIpc;
    about?: PhoneAboutIpc;
    models?: PhoneModelsIpc;
    finish?: PhoneFinishIpc;
    recovery?: PhoneRecoveryIpc;
    summaries?: PhoneSummariesIpc;
  } = {},
) {
  const {
    vault = createMockPhoneVault(),
    recorder = createMockPhoneRecorder({ now: timer.now }),
    about = createMockPhoneAbout(),
    models = createMockPhoneModels({ now: timer.now }),
    finish = createMockPhoneFinish({ now: timer.now }),
    recovery = createMockPhoneRecovery(),
    summaries = createMockPhoneSummaries(),
    ...rest
  } = props;
  const { ipc, calls } = recordingIpc(phoneIpc(base, vault, recorder, { about, models, finish, recovery, summaries }));
  const user = userEvent.setup();
  render(<PhoneRoot ipc={ipc} timer={timer} {...rest} />);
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

/** What the page's style sheets declare for `el` (the last matching rule wins), as written:
 * token values stay `var(--name)`. */
function ruleStyles(el: Element) {
  const out = {
    position: "",
    top: "",
    width: "",
    height: "",
    minHeight: "",
    paddingBottom: "",
    paddingLeft: "",
    paddingRight: "",
    lineHeight: "",
  };
  for (const sheet of Array.from(document.styleSheets)) {
    for (const rule of Array.from(sheet.cssRules)) {
      if (!(rule instanceof CSSStyleRule)) continue;
      let matches = false;
      try {
        matches = el.matches(rule.selectorText);
      } catch {
        continue;
      }
      if (!matches) continue;
      const s = rule.style;
      if (s.position !== "") out.position = s.position;
      if (s.top !== "") out.top = s.top;
      if (s.width !== "") out.width = s.width;
      if (s.height !== "") out.height = s.height;
      if (s.minHeight !== "") out.minHeight = s.minHeight;
      if (s.paddingBottom !== "") out.paddingBottom = s.paddingBottom;
      if (s.paddingLeft !== "") out.paddingLeft = s.paddingLeft;
      if (s.paddingRight !== "") out.paddingRight = s.paddingRight;
      if (s.lineHeight !== "") out.lineHeight = s.lineHeight;
    }
  }
  return out;
}

/** A token's value in the light theme (`var(--lineHeightBase200)` -> "16px"); a plain value as is. */
function themeValue(v: string): string {
  const name = /^var\(--([A-Za-z0-9]+)\)$/.exec(v)?.[1];
  return name === undefined ? v : String((webLightTheme as unknown as Record<string, string>)[name]);
}

const nav = () => screen.getByRole("navigation", { name: "Sections" });
const main = () => screen.getByRole("main");

/** Waits for the meeting list's read and for the effects of the render that showed it (the
 * list's effect tells the recovery notices the list has loaded; T10.8n). The phone's spinner is
 * looked for over the whole page. */
const listLoaded = () => sharedListLoaded(() => document.body);

/** Noon on Tuesday 3 Nov 2026, local time: 2 Nov is Yesterday, 1 Nov is Last week. */
const TUESDAY_NOON = at(10, 3, 12, 0);

/** Every state the desktop's list names, on meetings with a new summary too, at fixed local
 * times, with the line the phone shows for each (with `TUESDAY_NOON` as now). */
function busyMeetings(): [MeetingListItem, string][] {
  const [a, b, c, d] = sampleMeetings(SAMPLE_NOW);
  return [
    [{ ...a, started_at_ms: at(10, 2, 9, 5), state: "Recording", duration_ms: null, new_summary: true }, "09:05"],
    [
      { ...b, started_at_ms: at(10, 2, 8, 0), duration_ms: 34 * 60_000, state: "Processing", summary_elsewhere: false },
      "08:00 · 34 min",
    ],
    [{ ...c, started_at_ms: at(10, 1, 17, 30), state: "Interrupted", duration_ms: null }, "1 Nov 2026 17:30"],
    [
      { ...d, started_at_ms: at(9, 25, 21, 35), duration_ms: 95 * 60_000, state: "Unprocessed", new_summary: true },
      "25 Oct 2026 21:35 · 95 min",
    ],
  ];
}

/** Moves `timer` on by `ms` one poll interval at a time, letting each poll's answer land: the
 * screen skips a tick while a poll is unanswered, so one big step would send one poll. */
async function inPolls(timer: ManualTimer, ms: number) {
  for (let left = ms; left > 0; left -= RECORD_POLL_MS) {
    await act(async () => timer.advance(Math.min(RECORD_POLL_MS, left)));
  }
}

/** A recording view in `state` (`elapsed` ms heard). */
function recView(state: PhoneRecordingState, elapsed = 0): PhoneRecordingView {
  return {
    state,
    elapsed_ms: elapsed,
    level_dbfs: null,
    speaking: false,
    problem: null,
    note: null,
    note_id: null,
    note_recorded_ms: null,
    finishing: false,
  };
}

type Waiting = { method: "start" | "stop" | "poll"; answer(v: PhoneRecordingView): void };

/** A recorder whose every call waits until the test answers it. */
function deferredRecorder() {
  const waiting: Waiting[] = [];
  const call = (method: Waiting["method"]) => () =>
    new Promise<PhoneRecordingView>((answer) => {
      waiting.push({ method, answer });
    });
  const recorder: PhoneRecordingIpc = {
    startPhoneRecording: call("start"),
    stopPhoneRecording: call("stop"),
    phoneRecording: call("poll"),
    phoneRecordingNoteSeen: async () => {},
  };
  return {
    recorder,
    /** The oldest unanswered call of `method`. */
    take(method: Waiting["method"]): Waiting {
      const i = waiting.findIndex((w) => w.method === method);
      if (i < 0) throw new Error(`no unanswered ${method}`);
      return waiting.splice(i, 1)[0];
    },
    pending: (method: Waiting["method"]) => waiting.filter((w) => w.method === method).length,
  };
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
    renderPhone(createMockIpc({ now: SAMPLE_NOW, meetings }), createManualTimer(TUESDAY_NOON));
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

  it("phone shell: a meeting not finished on another device says so, from synced rows", async () => {
    const [a, b] = sampleMeetings(SAMPLE_NOW);
    const away = {
      ...b,
      started_at_ms: at(10, 2, 8, 0),
      duration_ms: null,
      state: "UnfinishedElsewhere" as const,
      new_summary: false,
      summary_elsewhere: false,
    };
    // The desktop's line and the phone's agree on it; the phone still hides this process's own states.
    expect(phoneLine(away, true)).toBe(`08:00 · ${UNFINISHED_ELSEWHERE_COPY.list}`);
    expect(secondaryLine(away, undefined, true)).toBe(phoneLine(away, true));
    expect(phoneLine({ ...away, state: "Interrupted" }, true)).toBe("08:00");
    renderPhone(createMockIpc({ now: SAMPLE_NOW, meetings: [a, away] }), createManualTimer(TUESDAY_NOON));
    await listLoaded();
    expect(within(main()).getByText(`08:00 · ${UNFINISHED_ELSEWHERE_COPY.list}`)).toBeInTheDocument();
    expect(main().textContent).not.toContain("Interrupted");
  });

  it("phone shell: a meeting opens read-only, its citation leads to the transcript, Back returns", async () => {
    const { user } = renderPhone();
    await listLoaded();
    const first = sampleMeetings(SAMPLE_NOW)[1];
    await user.click(within(main()).getByRole("button", { name: new RegExp(`^${first.title}`) }));
    expect(await screen.findByRole("heading", { level: 1, name: first.title })).toBeInTheDocument();
    expect(await screen.findByRole("heading", { name: "TL;DR" })).toBeInTheDocument();
    // Nothing to change on the phone; Export (T10.5c) is the one action beside the tabs.
    expect(screen.queryAllByRole("button", { name: /^Edit / })).toEqual([]);
    expect(screen.queryByRole("button", { name: /Re-summarise|Export to Obsidian|Speakers|Find/ })).toBeNull();
    expect(screen.getByRole("button", { name: PHONE_EXPORT })).toBeInTheDocument();

    await user.click(screen.getAllByRole("button", { name: /^Show line \d+ in the transcript$/ })[0]);
    expect(screen.getByRole("tab", { name: "Transcript" })).toHaveAttribute("aria-selected", "true");
    const table = screen.getByRole("table", { name: "Transcript" });
    expect(within(table).getAllByRole("row").some((r) => r.getAttribute("aria-current") === "true")).toBe(true);
    expect(within(table).queryAllByRole("button")).toEqual([]);

    await user.click(screen.getByRole("button", { name: "Back to meetings" }));
    expect(await screen.findByRole("heading", { level: 1, name: "Meetings" })).toBeInTheDocument();
  });

  it("phone shell: Record starts a recording and shows the time, the level, the voice dot and Stop", async () => {
    const { user, calls, timer } = renderPhone();
    await listLoaded();
    await user.click(within(nav()).getByRole("button", { name: "Record" }));
    expect(within(nav()).getByRole("button", { name: "Record" })).toHaveAttribute("aria-current", "page");
    expect(await within(main()).findByText("Listening")).toBeInTheDocument();
    expect(within(main()).getByLabelText("Elapsed")).toHaveTextContent("0:00");
    expect(within(main()).getByText(RECORD_KEPT)).toBeInTheDocument();
    // The mock speaks for 2 s, then is quiet for 1 s; the screen asks every RECORD_POLL_MS.
    await inPolls(timer, 1_000);
    await waitFor(() => expect(within(main()).getByLabelText("Elapsed")).toHaveTextContent("0:01"));
    expect(within(main()).getByRole("img", { name: "You speaking" })).toBeInTheDocument();
    const level = within(main()).getByRole("progressbar", { name: "You level" });
    expect(Number(level.getAttribute("aria-valuenow"))).toBeGreaterThan(0.5);
    await inPolls(timer, 1_400);
    await waitFor(() => expect(within(main()).getByRole("img", { name: "You quiet" })).toBeInTheDocument());
    expect(Number(within(main()).getByRole("progressbar", { name: "You level" }).getAttribute("aria-valuenow"))).toBeLessThan(0.2);

    await user.click(within(main()).getByRole("button", { name: "Stop" }));
    await act(async () => timer.advance(RECORD_POLL_MS));
    expect(await within(main()).findByText(RECORD_STOPPED)).toBeInTheDocument();
    expect(within(main()).getByLabelText("Elapsed")).toHaveTextContent("0:02");
    expect(within(main()).queryByRole("button", { name: "Stop" })).toBeNull();
    expect(within(main()).getByRole("button", { name: RECORD_AGAIN })).toBeInTheDocument();
    // Once it ended the screen stops asking.
    const asked = calls.filter((c) => c === "phoneRecording").length;
    await inPolls(timer, 10 * RECORD_POLL_MS);
    expect(calls.filter((c) => c === "phoneRecording").length).toBe(asked);
    expect(calls.filter((c) => c === "startPhoneRecording")).toHaveLength(1);
    expect(calls.filter((c) => c === "stopPhoneRecording")).toHaveLength(1);

    // Record again starts a new recording from nothing.
    await user.click(within(main()).getByRole("button", { name: RECORD_AGAIN }));
    expect(await within(main()).findByText("Listening")).toBeInTheDocument();
    expect(within(main()).getByLabelText("Elapsed")).toHaveTextContent("0:00");
    expect(calls.filter((c) => c === "startPhoneRecording")).toHaveLength(2);
  });

  it("phone shell: a recording goes on while another tab is open, and Record does not start another", async () => {
    const { user, calls, timer } = renderPhone();
    await listLoaded();
    await user.click(within(nav()).getByRole("button", { name: "Record" }));
    await within(main()).findByText("Listening");
    await user.click(within(nav()).getByRole("button", { name: "Settings" }));
    await inPolls(timer, 5_000);
    await user.click(within(nav()).getByRole("button", { name: "Record" }));
    await waitFor(() => expect(within(main()).getByLabelText("Elapsed")).toHaveTextContent("0:05"));
    expect(calls.filter((c) => c === "startPhoneRecording")).toHaveLength(1);
  });

  it("phone shell: a refused start shows the app's words and offers Record again", async () => {
    const refusal = {
      kind: "microphone_permission",
      message: "An invented refusal of the microphone.",
      retryable: false,
    };
    const { user, calls } = renderPhone(undefined, undefined, {
      recorder: createMockPhoneRecorder({ refuse: refusal }),
    });
    await listLoaded();
    await user.click(within(nav()).getByRole("button", { name: "Record" }));
    expect(await within(main()).findByText(refusal.message)).toBeInTheDocument();
    expect(within(main()).queryByText("Listening")).toBeNull();
    await user.click(within(main()).getByRole("button", { name: RECORD_AGAIN }));
    await waitFor(() => expect(calls.filter((c) => c === "startPhoneRecording")).toHaveLength(2));
    expect(await within(main()).findByText(refusal.message)).toBeInTheDocument();
  });

  it("phone shell: a recording that ends by itself says why", async () => {
    const problem = "An invented reason the recording stopped.";
    const timer = createManualTimer(SAMPLE_NOW);
    const { user } = renderPhone(undefined, timer, {
      recorder: createMockPhoneRecorder({ now: timer.now, failAfter: { ms: 1_500, problem } }),
    });
    await listLoaded();
    await user.click(within(nav()).getByRole("button", { name: "Record" }));
    await within(main()).findByText("Listening");
    await inPolls(timer, 2_000);
    expect(await within(main()).findByText(problem)).toBeInTheDocument();
    expect(within(main()).getByText(RECORD_STOPPED)).toBeInTheDocument();
    expect(within(main()).getByLabelText("Elapsed")).toHaveTextContent("0:01");
    expect(within(main()).getByRole("button", { name: RECORD_AGAIN })).toBeInTheDocument();
  });

  it("phone shell: the recording's note shows while it records and after it ends", async () => {
    const note = "An invented note about this meeting.";
    const timer = createManualTimer(SAMPLE_NOW);
    const { user } = renderPhone(undefined, timer, {
      recorder: createMockPhoneRecorder({ now: timer.now, note }),
    });
    await listLoaded();
    await user.click(within(nav()).getByRole("button", { name: "Record" }));
    await within(main()).findByText("Listening");
    expect(within(main()).getByText(note)).toBeInTheDocument();
    await user.click(within(main()).getByRole("button", { name: "Stop" }));
    await act(async () => timer.advance(RECORD_POLL_MS));
    expect(await within(main()).findByText(RECORD_STOPPED)).toBeInTheDocument();
    expect(within(main()).getByText(note)).toBeInTheDocument();
  });

  it("phone shell: while a meeting's cleanup runs the screen asks every few seconds, so its note shows", async () => {
    const note = "An invented note a cleanup left.";
    const timer = createManualTimer(SAMPLE_NOW);
    const recorder = createMockPhoneRecorder({ now: timer.now, cleanup: { ms: 12_000, note } });
    const { user, calls } = renderPhone(undefined, timer, { recorder });
    await listLoaded();
    await user.click(within(nav()).getByRole("button", { name: "Record" }));
    await within(main()).findByText("Listening");
    const recordedAt = timer.now();
    await user.click(within(main()).getByRole("button", { name: "Stop" }));
    await act(async () => timer.advance(RECORD_POLL_MS));
    expect(await within(main()).findByText(RECORD_STOPPED)).toBeInTheDocument();
    expect(within(main()).queryByText(note, { exact: false })).toBeNull();
    // Not every RECORD_POLL_MS any more: once per FINISHING_POLL_MS.
    const asked = calls.filter((c) => c === "phoneRecording").length;
    await act(async () => timer.advance(FINISHING_POLL_MS - RECORD_POLL_MS));
    expect(calls.filter((c) => c === "phoneRecording").length).toBe(asked);
    await act(async () => timer.advance(RECORD_POLL_MS));
    expect(calls.filter((c) => c === "phoneRecording").length).toBe(asked + 1);
    // The cleanup ends: its note shows without reopening the screen, and the asking stops.
    await act(async () => timer.advance(FINISHING_POLL_MS));
    expect(within(main()).queryByText(note, { exact: false })).toBeNull();
    await act(async () => timer.advance(FINISHING_POLL_MS));
    expect(await within(main()).findByText(note, { exact: false })).toBeInTheDocument();
    // Its meeting is named beside the owner's words, and the Record screen, which drew it,
    // acknowledges it.
    expect(within(main()).getByText(noteMeetingLine(recordedAt))).toBeInTheDocument();
    expect(noteMeetingLine(recordedAt)).toMatch(/^Meeting recorded at \d\d:\d\d$/);
    await waitFor(() => expect(recorder.seenNotes).toEqual([1]));
    const after = calls.filter((c) => c === "phoneRecording").length;
    for (let i = 0; i < 3; i++) await act(async () => timer.advance(FINISHING_POLL_MS));
    expect(calls.filter((c) => c === "phoneRecording").length).toBe(after);
  });

  it("phone shell: a cleanup's note reaching another tab is never acknowledged", async () => {
    const note = "An invented note a cleanup left.";
    const timer = createManualTimer(SAMPLE_NOW);
    const recorder = createMockPhoneRecorder({ now: timer.now, cleanup: { ms: 6_000, note } });
    const { user, calls } = renderPhone(undefined, timer, { recorder });
    await listLoaded();
    await user.click(within(nav()).getByRole("button", { name: "Record" }));
    await within(main()).findByText("Listening");
    await user.click(within(main()).getByRole("button", { name: "Stop" }));
    await act(async () => timer.advance(RECORD_POLL_MS));
    await within(main()).findByText(RECORD_STOPPED);
    // Another tab is open while the 5 s polls bring the note: it is not drawn, so not seen.
    await user.click(within(nav()).getByRole("button", { name: "Settings" }));
    const polls = calls.filter((c) => c === "phoneRecording").length;
    for (let i = 0; i < 3; i++) await act(async () => timer.advance(FINISHING_POLL_MS));
    expect(calls.filter((c) => c === "phoneRecording").length).toBeGreaterThan(polls);
    expect((await recorder.phoneRecording()).note_id).toBe(1);
    expect(recorder.seenNotes).toEqual([]);
    expect(calls).not.toContain("phoneRecordingNoteSeen");
  });

  it("phone shell: while a start is unsettled an idle answer is not shown, and Stop is offered", async () => {
    const d = deferredRecorder();
    const { user, timer } = renderPhone(undefined, undefined, { recorder: d.recorder });
    await listLoaded();
    await act(async () => d.take("poll").answer(recView("idle")));
    await user.click(within(nav()).getByRole("button", { name: "Record" }));
    expect(within(main()).getByRole("progressbar", { name: RECORD_STARTING })).toBeInTheDocument();
    expect(within(main()).getByRole("button", { name: "Stop" })).toBeEnabled();
    // A poll answered with Rust's state from before the start (idle) is not shown.
    await act(async () => timer.advance(RECORD_POLL_MS));
    await act(async () => d.take("poll").answer(recView("idle")));
    expect(within(main()).getByRole("progressbar", { name: RECORD_STARTING })).toBeInTheDocument();
    expect(within(main()).queryByRole("button", { name: RECORD_AGAIN })).toBeNull();
    expect(within(main()).queryByRole("button", { name: "Record" })).toBeNull();
    await act(async () => d.take("start").answer(recView("recording", 400)));
    expect(within(main()).getByText("Listening")).toBeInTheDocument();
    expect(within(main()).getByLabelText("Elapsed")).toHaveTextContent("0:00");
  });

  it("phone shell: a start whose answer came after a newer poll asks once more", async () => {
    const d = deferredRecorder();
    const { user, timer } = renderPhone(undefined, undefined, { recorder: d.recorder });
    await listLoaded();
    await act(async () => d.take("poll").answer(recView("idle")));
    await user.click(within(nav()).getByRole("button", { name: "Record" }));
    await act(async () => timer.advance(RECORD_POLL_MS));
    await act(async () => d.take("poll").answer(recView("starting")));
    // The start's own answer is older than the poll just shown, so it is dropped, and the
    // screen asks again at once (no tick needed).
    expect(d.pending("poll")).toBe(0);
    await act(async () => d.take("start").answer(recView("recording", 1_200)));
    expect(d.pending("poll")).toBe(1);
    await act(async () => d.take("poll").answer(recView("recording", 1_300)));
    expect(within(main()).getByText("Listening")).toBeInTheDocument();
    expect(within(main()).getByLabelText("Elapsed")).toHaveTextContent("0:01");
  });

  it("phone shell: an older poll answered after Stop never takes the screen back, and polls never overlap", async () => {
    const d = deferredRecorder();
    const { user, timer } = renderPhone(undefined, undefined, { recorder: d.recorder });
    await listLoaded();
    await act(async () => d.take("poll").answer(recView("idle")));
    await user.click(within(nav()).getByRole("button", { name: "Record" }));
    await act(async () => d.take("start").answer(recView("recording")));
    // A poll goes out and is not answered: further ticks send nothing while it is in flight.
    await act(async () => timer.advance(RECORD_POLL_MS));
    expect(d.pending("poll")).toBe(1);
    await act(async () => timer.advance(5 * RECORD_POLL_MS));
    expect(d.pending("poll")).toBe(1);
    const older = d.take("poll");
    await user.click(within(main()).getByRole("button", { name: "Stop" }));
    await act(async () => d.take("stop").answer(recView("stopping", 2_000)));
    expect(within(main()).getByRole("button", { name: "Stop" })).toBeDisabled();
    // The poll sent before Stop answers "recording" late: the screen stays stopping.
    await act(async () => older.answer(recView("recording", 1_000)));
    expect(within(main()).getByRole("button", { name: "Stop" })).toBeDisabled();
    expect(within(main()).getByLabelText("Elapsed")).toHaveTextContent("0:02");
    // Polling goes on once nothing is in flight.
    await act(async () => timer.advance(RECORD_POLL_MS));
    expect(d.pending("poll")).toBe(1);
  });

  it("phone shell: Stop while starting ends the screen's recording, and the late start is not shown", async () => {
    const d = deferredRecorder();
    const { user } = renderPhone(undefined, undefined, { recorder: d.recorder });
    await listLoaded();
    await act(async () => d.take("poll").answer(recView("idle")));
    await user.click(within(nav()).getByRole("button", { name: "Record" }));
    await user.click(within(main()).getByRole("button", { name: "Stop" }));
    await act(async () => d.take("stop").answer(recView("ended")));
    expect(within(main()).getByText(RECORD_STOPPED)).toBeInTheDocument();
    expect(within(main()).getByRole("button", { name: RECORD_AGAIN })).toBeInTheDocument();
    // The prompt answers late; Rust dropped that start and says ended.
    await act(async () => d.take("start").answer(recView("ended")));
    expect(within(main()).getByText(RECORD_STOPPED)).toBeInTheDocument();
    expect(within(main()).queryByText("Listening")).toBeNull();
  });

  it("phone shell: a recording already on when the app opens shows on Record without a new start", async () => {
    const timer = createManualTimer(SAMPLE_NOW);
    const recorder = createMockPhoneRecorder({ now: timer.now });
    await recorder.startPhoneRecording();
    timer.advance(3_000);
    const { user, calls } = renderPhone(undefined, timer, { recorder });
    await listLoaded();
    await user.click(within(nav()).getByRole("button", { name: "Record" }));
    await waitFor(() => expect(within(main()).getByLabelText("Elapsed")).toHaveTextContent("0:03"));
    expect(calls).not.toContain("startPhoneRecording");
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
      const { ipc, calls } = recordingIpc(phoneIpc(createMockIpc(), createMockPhoneVault(), createMockPhoneRecorder()));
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

  // The tour of every screen, in parts so each stays well inside the test timeout under load
  // (T10.8r: none above about 1.5 s alone). Each part calls only what the phone registers and
  // reaches the commands `TOUR_REACHES` gives it; the last test checks that together those lists
  // name every command and event the phone registers, so it holds when run alone or filtered.
  const TOUR_REACHES: Record<number, string[]> = {
    1: ["listMeetings", "getMeeting", "phoneRecording", "phoneRecoveredRecordings", "phoneRecoveredSeen", "phoneMeetingFinish", "onDamageEvent", "onSyncEvent"],
    2: ["listPersons", "speakerSample", "ignoreSpeaker", "unignoreSpeaker"],
    3: ["saveVoice"],
    4: ["linkSpeaker", "notThisPerson"],
    5: ["startPhoneRecording", "stopPhoneRecording", "phoneRecordingNoteSeen", "appInfo", "exportPhoneMeeting"],
    6: ["phoneVault", "choosePhoneVault", "clearPhoneVault", "phoneModels", "removePhoneModel", "downloadPhoneModel", "stopPhoneModelDownload"],
    7: ["syncView", "joinSync", "syncDevices"],
    8: ["setSyncDictionary", "setSyncVoiceprints", "setSyncDeviceName", "removeSyncDevice"],
    9: ["thirdPartyNotices"],
    10: ["finishPhoneMeeting"],
    11: ["damagedItems", "repairFromSync"],
    12: ["damageBanner", "dismissDamageBanner"],
    13: ["phoneSummaries", "setPhoneSummaryOrder", "pickPhoneService", "setPhoneApiKey", "removePhoneApiKey"],
    14: ["stopWaitingSummary"],
  };
  /** The parts defined, by number (filled as the file is collected, filtered or not). */
  const tourParts = new Set<number>();
  const tourNote = "An invented note the tour's cleanup leaves.";
  const tourMeetings = () =>
    sampleMeetings(SAMPLE_NOW).map((m, i) => (i === 2 ? { ...m, state: "Unprocessed" as const } : m));
  /** The phone for one part of the tour; with `failing` its first meeting read is refused, so the
   * tour walks a failed read and Try again too; with `synced` the phone already syncs. */
  function renderTour(failing = false, damaged = false, synced = false, waiting = false) {
    const timer = createManualTimer(SAMPLE_NOW);
    const meetings = tourMeetings();
    const base = createMockIpc({
      now: SAMPLE_NOW,
      meetings,
      waitingFor: waiting ? { [meetings[1].id]: "Waiting for Invented desk to write the summary." } : undefined,
      damaged: damaged ? { counts: { meetings: 1 }, syncOn: true } : undefined,
      sync: synced ? { phone: true, setUp: true } : undefined,
      // The mock's Repair steps on the tour's timer.
      timer: damaged ? timer : undefined,
    });
    const rendered = renderPhone(failing ? failingOnce(base) : base, timer, {
      models: createMockPhoneModels({ now: timer.now, held: { "parakeet-tdt-110m": 1_000_000 } }),
      recorder: createMockPhoneRecorder({ now: timer.now, cleanup: { ms: 0, note: tourNote } }),
      recovery: createMockPhoneRecovery({ recovered: [{ meeting: meetings[0].id, saved_ms: 90_000 }] }),
    });
    return { ...rendered, timer, meetings };
  }
  /** One part of the tour: `body` walks it and returns what was called, which must be only what
   * the phone registers and must include the part's `TOUR_REACHES`. */
  function tourPart(n: number, title: string, body: () => Promise<string[]>) {
    tourParts.add(n);
    it(`phone shell: tour ${n}, ${title}`, async () => {
      const calls = await body();
      const allowed = new Set<string>([...PHONE_COMMANDS, ...PHONE_EVENTS]);
      for (const c of calls) expect(allowed.has(c), c).toBe(true);
      for (const c of TOUR_REACHES[n]) expect(calls, c).toContain(c);
    });
  }

  tourPart(1, "the recovery notice, a failed read and a meeting's tabs", async () => {
    const { calls, user } = renderTour(true);
    await listLoaded();
    // The recovery notice (T10.4n): drawn, reported, dismissed.
    await within(main()).findByText("Recording recovered");
    await waitFor(() => expect(calls).toContain("phoneRecoveredSeen"));
    await user.click(within(main()).getByRole("button", { name: "Dismiss" }));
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
    return calls;
  });

  /** Opens the second sample meeting (it has a summary) on its Speakers tab (T10.2c). */
  async function tourSpeakers() {
    const tour = renderTour();
    await listLoaded();
    await tour.user.click(within(main()).getByRole("button", { name: new RegExp(`^${tour.meetings[1].title}`) }));
    await screen.findByRole("heading", { name: "TL;DR" });
    await tour.user.click(screen.getByRole("tab", { name: "Speakers" }));
    return tour;
  }

  tourPart(2, "a meeting's Speakers: play, ignore and back", async () => {
    const { calls, user } = await tourSpeakers();
    await user.click(await screen.findByRole("button", { name: "Play a sample of Speaker 2" }));
    await user.click(screen.getAllByRole("button", { name: "Ignore" })[0]);
    await user.click(await screen.findByRole("button", { name: /^Ignored/ }));
    await user.click(await screen.findByRole("button", { name: "Stop ignoring" }));
    return calls;
  });

  tourPart(3, "a meeting's Speakers: save a voice", async () => {
    // Saving a voice (T10.4).
    const { calls, user } = await tourSpeakers();
    await user.type(await screen.findByRole("combobox", { name: "Name of Speaker 3" }), "Dana Kowal{Enter}");
    await waitFor(() => expect(calls).toContain("saveVoice"));
    return calls;
  });

  it("phone speakers: a voice saved on an open meeting shows in its Named group without reopening it", async () => {
    // State carried across one mounted detail (the tour's Speakers parts each start afresh).
    const { calls, user } = await tourSpeakers();
    // The cards are shown (an unnamed voice and, in the open Named group, a named one) before
    // the new name is looked for.
    const field = await screen.findByRole("combobox", { name: "Name of Speaker 3" });
    await user.click(await screen.findByRole("button", { name: /^Named/ }));
    await screen.findByRole("button", { name: "Change name of Priya Shah" });
    expect(screen.queryByRole("button", { name: "Change name of Dana Kowal" })).toBeNull();
    await user.type(field, "Dana Kowal{Enter}");
    await waitFor(() => expect(calls).toContain("saveVoice"));
    expect(await screen.findByRole("button", { name: "Change name of Dana Kowal" })).toBeInTheDocument();
  });

  tourPart(4, "a meeting's Speakers: change a name, Not <name>", async () => {
    const { calls, user } = await tourSpeakers();
    await user.click(await screen.findByRole("button", { name: /^Named/ }));
    await user.click(await screen.findByRole("button", { name: "Change name of Priya Shah" }));
    const field = screen.getByRole("combobox", { name: "Name of Priya Shah" });
    await user.clear(field);
    await user.type(field, "Priya Shaw");
    await user.click(screen.getByRole("button", { name: "Save name of Priya Shah" }));
    await user.click(await screen.findByRole("button", { name: "Not Priya Shaw" }));
    await user.click(screen.getByRole("button", { name: "Back to meetings" }));
    await listLoaded();
    return calls;
  });

  tourPart(5, "recording, the theme and an export", async () => {
    const { calls, user, timer, meetings } = renderTour();
    await listLoaded();
    // The recording screen (T10.4h): Record starts, Stop stops; the cleanup's note is drawn and
    // acknowledged (T10.4).
    await user.click(within(nav()).getByRole("button", { name: "Record" }));
    await user.click(await within(main()).findByRole("button", { name: "Stop" }));
    await act(async () => timer.advance(RECORD_POLL_MS));
    await act(async () => timer.advance(FINISHING_POLL_MS));
    await within(main()).findByText(tourNote, { exact: false });
    await waitFor(() => expect(calls).toContain("phoneRecordingNoteSeen"));
    await user.click(within(nav()).getByRole("button", { name: "Settings" }));
    await user.click(within(main()).getByRole("radio", { name: "Dark" }));
    // Export with no folder chosen: the share sheet (T10.5c).
    await user.click(within(nav()).getByRole("button", { name: "Meetings" }));
    await listLoaded();
    await user.click(within(main()).getByRole("button", { name: new RegExp(`^${meetings[1].title}`) }));
    await user.click(await screen.findByRole("button", { name: PHONE_EXPORT }));
    await waitFor(() => expect(calls).toContain("exportPhoneMeeting"));
    return calls;
  });

  tourPart(6, "Settings: the vault and the models", async () => {
    const { calls, user } = renderTour();
    await listLoaded();
    await user.click(within(nav()).getByRole("button", { name: "Settings" }));
    // The Obsidian vault folder (T10.5bc).
    await user.click(await within(main()).findByRole("button", { name: PHONE_VAULT_CHOOSE }));
    await user.click(await within(main()).findByRole("button", { name: PHONE_VAULT_CLEAR }));
    await within(main()).findByText(PHONE_VAULT_NONE);
    // The models page (T10.4g, the tour's mock holds part of Parakeet 110M): remove, download,
    // stop.
    await user.click(await within(main()).findByRole("button", { name: "Remove Parakeet 110M" }));
    await user.click(await within(main()).findByRole("button", { name: "Download Parakeet 110M" }));
    await user.click(await within(main()).findByRole("button", { name: "Stop Parakeet 110M" }));
    return calls;
  });

  tourPart(7, "Settings: Sync, joining with a pairing code", async () => {
    const { calls, user } = renderTour();
    await listLoaded();
    await user.click(within(nav()).getByRole("button", { name: "Settings" }));
    // Sync (T10.8d): join with a pairing code, then the devices.
    const sync = within(main()).getByRole("region", { name: "Sync" });
    await user.type(await within(sync).findByRole("textbox", { name: "Server address" }), "https://sync.example.com");
    await user.type(within(sync).getByRole("textbox", { name: "Pairing code" }), MOCK_SYNC_CODE);
    await user.click(within(sync).getByRole("button", { name: "Join" }));
    await within(sync).findByText(PHONE_SYNC.this_device);
    return calls;
  });

  tourPart(8, "Settings: Sync, the phone's name, both switches and removing the phone", async () => {
    const { calls, user } = renderTour(false, false, true);
    await listLoaded();
    await user.click(within(nav()).getByRole("button", { name: "Settings" }));
    const sync = within(main()).getByRole("region", { name: "Sync" });
    await within(sync).findByText(PHONE_SYNC.this_device);
    const name = within(sync).getByRole("form", { name: PHONE_SYNC.name_label });
    await user.type(within(name).getByRole("textbox", { name: PHONE_SYNC.name_label }), " pocket");
    await user.click(within(name).getByRole("button", { name: "Save name" }));
    await waitFor(() => expect(calls).toContain("setSyncDeviceName"));
    await waitFor(() => expect(within(sync).getByRole("switch", { name: "Sync Dictionary words" })).toBeEnabled());
    await user.click(within(sync).getByRole("switch", { name: "Sync Dictionary words" }));
    await user.click(within(sync).getByRole("switch", { name: "Sync voiceprints" }));
    await user.click(within(sync).getByRole("button", { name: PHONE_SYNC.remove }));
    await user.click(within(within(sync).getByRole("group", { name: PHONE_SYNC.remove })).getByRole("button", { name: "Remove" }));
    await within(sync).findByRole("button", { name: "Join" });
    return calls;
  });

  tourPart(9, "Settings: the notices", async () => {
    const { calls, user } = renderTour();
    await listLoaded();
    await user.click(within(nav()).getByRole("button", { name: "Settings" }));
    // The third-party notices (T10.6d).
    await user.click(within(main()).getByRole("button", { name: PHONE_NOTICES }));
    await within(main()).findByRole("document", { name: PHONE_NOTICES });
    await user.click(screen.getByRole("button", { name: "Back to Settings" }));
    return calls;
  });

  tourPart(10, "finishing a meeting whose cleanup did not complete", async () => {
    const { calls, user, meetings } = renderTour();
    await listLoaded();
    // Finish on a meeting whose cleanup did not complete (T10.4m), from the list.
    await user.click(within(main()).getByRole("button", { name: new RegExp(`^${meetings[2].title}`) }));
    await user.click(await screen.findByRole("button", { name: PHONE_FINISH }));
    await screen.findByRole("status");
    return calls;
  });

  tourPart(11, "damaged items: the banner, Details and Repair", async () => {
    const { calls, user, timer } = renderTour(false, true);
    await listLoaded();
    await user.click(await within(main()).findByRole("button", { name: PHONE_DAMAGED_COPY.details_button }));
    const dialog = await screen.findByRole("dialog");
    await user.click(await within(dialog).findByRole("button", { name: PHONE_DAMAGED_COPY.repair_button }));
    act(() => timer.advance(MOCK_REPAIR_STEP_MS));
    act(() => timer.advance(MOCK_REPAIR_STEP_MS));
    await within(dialog).findByText(PHONE_DAMAGED_COPY.result_none);
    await user.click(within(dialog).getByRole("button", { name: PHONE_DAMAGED_COPY.close }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    return calls;
  });

  tourPart(12, "damaged items: Dismiss", async () => {
    // A phone whose damage stays (no Repair).
    const { calls, user } = renderTour(false, true);
    await listLoaded();
    const bar = (await within(main()).findByText(PHONE_DAMAGED_COPY.banner)).closest("[role=status]") as HTMLElement;
    await user.click(within(bar).getByRole("button", { name: PHONE_DAMAGED_COPY.dismiss }));
    await waitFor(() => expect(calls).toContain("dismissDamageBanner"));
    return calls;
  });

  tourPart(13, "Settings: Summaries, a computer and the online service with its key", async () => {
    const { calls, user } = renderTour();
    await listLoaded();
    await user.click(within(nav()).getByRole("button", { name: "Settings" }));
    const region = within(main()).getByRole("region", { name: "Summaries" });
    await untilShown(() => within(region).getByRole("checkbox", { name: "Use On Desk (local model)" }));
    await user.click(within(region).getByRole("checkbox", { name: "Use On Desk (local model)" }));
    await untilShown(() => within(region).getByRole("button", { name: "Move On Desk (local model) down" }));
    await user.selectOptions(within(region).getByRole("combobox", { name: ORDER_COPY.page.service_label }), "AnthropicApi");
    await untilShown(() => within(region).getByRole("button", { name: "Set up anthropic api" }));
    await user.click(within(region).getByRole("button", { name: "Set up anthropic api" }));
    const form = within(region).getByRole("group", { name: "Anthropic API" });
    await user.type(within(form).getByRole("textbox", { name: "Model" }), "claude-invented");
    await user.click(within(form).getByRole("button", { name: "Use this endpoint" }));
    await untilShown(() => within(region).getByLabelText("API key"));
    await user.type(within(region).getByLabelText("API key"), "sk-ant-invented");
    await user.click(within(region).getByRole("button", { name: "Save key" }));
    await untilShown(() => within(region).getByRole("button", { name: "Remove key" }));
    await user.click(within(region).getByRole("button", { name: "Remove key" }));
    await untilShown(() => within(region).getByRole("button", { name: "Save key" }));
    return calls;
  });

  tourPart(14, "a meeting's waiting banner and Stop", async () => {
    const { calls, user, meetings } = renderTour(false, false, false, true);
    await listLoaded();
    await user.click(within(main()).getByRole("button", { name: new RegExp(`^${meetings[1].title}`) }));
    await untilShown(() => screen.getByRole("button", { name: "Stop the summary on Invented desk" }));
    await user.click(screen.getByRole("button", { name: "Stop the summary on Invented desk" }));
    await untilShown(() => expect(calls).toContain("stopWaitingSummary"));
    return calls;
  });

  it("phone shell: the tour's parts together call every command the phone registers", () => {
    expect([...tourParts].sort((a, b) => a - b)).toEqual(Object.keys(TOUR_REACHES).map(Number));
    expect(new Set(Object.values(TOUR_REACHES).flat())).toEqual(new Set([...PHONE_COMMANDS, ...PHONE_EVENTS]));
  });

  it("phone finish: a meeting whose cleanup did not complete offers Finish, shows it running, then reads the meeting again", async () => {
    const timer = createManualTimer(SAMPLE_NOW);
    const meetings = sampleMeetings(SAMPLE_NOW).map((m, i) => (i === 1 ? { ...m, state: "Unprocessed" as const } : m));
    const { user, calls } = renderPhone(createMockIpc({ now: SAMPLE_NOW, meetings }), timer);
    await listLoaded();
    await user.click(within(main()).getAllByRole("button")[1]);
    expect(await screen.findByText(PHONE_FINISH_INTRO)).toBeInTheDocument();
    const reads = () => calls.filter((c) => c === "getMeeting").length;
    expect(reads()).toBe(1);
    await user.click(screen.getByRole("button", { name: PHONE_FINISH }));
    expect(await screen.findByRole("status")).toHaveTextContent(PHONE_FINISHING);
    expect(screen.queryByRole("button", { name: PHONE_FINISH })).toBeNull();
    expect(calls.filter((c) => c === "finishPhoneMeeting")).toHaveLength(1);
    // Asked again every few seconds while it runs; once it ends the meeting is read again.
    const looks = calls.filter((c) => c === "phoneMeetingFinish").length;
    await act(async () => timer.advance(FINISHING_POLL_MS - 1));
    expect(calls.filter((c) => c === "phoneMeetingFinish")).toHaveLength(looks);
    expect(FINISHING_POLL_MS).toBeGreaterThanOrEqual(MOCK_FINISH_MS);
    await act(async () => timer.advance(1));
    await waitFor(() => expect(reads()).toBe(2));
    expect(screen.queryByRole("status")).toBeNull();
    // The mock's meeting still reads Unprocessed: Finish is offered again, with nothing wrong said.
    expect(screen.getByRole("button", { name: PHONE_FINISH })).toBeInTheDocument();
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("phone finish: a finish that did not finish the meeting says so and offers Finish again", async () => {
    const timer = createManualTimer(SAMPLE_NOW);
    const problem = "An invented account of a cleanup that failed.";
    const meetings = sampleMeetings(SAMPLE_NOW).map((m, i) => (i === 1 ? { ...m, state: "Unprocessed" as const } : m));
    const { user } = renderPhone(createMockIpc({ now: SAMPLE_NOW, meetings }), timer, {
      finish: createMockPhoneFinish({ now: timer.now, problem }),
    });
    await listLoaded();
    await user.click(within(main()).getAllByRole("button")[1]);
    await user.click(await screen.findByRole("button", { name: PHONE_FINISH }));
    await screen.findByRole("status");
    await act(async () => timer.advance(FINISHING_POLL_MS));
    expect(await screen.findByText(problem)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: PHONE_FINISH })).toBeInTheDocument();
  });

  it("phone finish: a refused Finish shows the phone's words and offers it again", async () => {
    const refusal = { kind: "models_missing", message: "An invented refusal to finish.", retryable: false };
    const meetings = sampleMeetings(SAMPLE_NOW).map((m, i) => (i === 1 ? { ...m, state: "Unprocessed" as const } : m));
    const { user } = renderPhone(createMockIpc({ now: SAMPLE_NOW, meetings }), undefined, {
      finish: createMockPhoneFinish({ refuse: refusal }),
    });
    await listLoaded();
    await user.click(within(main()).getAllByRole("button")[1]);
    await user.click(await screen.findByRole("button", { name: PHONE_FINISH }));
    expect(await screen.findByText(refusal.message)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: PHONE_FINISH })).toBeEnabled();
    expect(screen.queryByRole("status")).toBeNull();
  });

  it("phone finish: a settled meeting, or one whose recording is not on this phone, offers no Finish", async () => {
    const samples = sampleMeetings(SAMPLE_NOW);
    const away = { ...samples[2], state: "Unprocessed" as const };
    const meetings = samples.map((m, i) => (i === 2 ? away : m));
    const details = { [away.id]: { ...sampleDetail(away), audio_kept: false } };
    const { user } = renderPhone(createMockIpc({ now: SAMPLE_NOW, meetings, details }));
    await listLoaded();
    // Positive control: the same page offers it for an unfinished meeting with its recording.
    expect(sampleDetail(away)).toMatchObject({ state: "Unprocessed", audio_kept: true });
    await user.click(within(main()).getAllByRole("button")[1]);
    await screen.findByRole("heading", { name: "TL;DR" });
    expect(screen.queryByRole("button", { name: PHONE_FINISH })).toBeNull();
    await user.click(screen.getByRole("button", { name: "Back to meetings" }));
    await listLoaded();
    await user.click(within(main()).getAllByRole("button")[2]);
    await screen.findByRole("heading", { level: 1, name: away.title });
    await screen.findByRole("tab", { name: "Summary" });
    expect(screen.queryByText(PHONE_FINISH_INTRO)).toBeNull();
    expect(screen.queryByRole("button", { name: PHONE_FINISH })).toBeNull();
  });

  it("phone finish: a meeting another device recorded offers no Finish, even with audio read as kept", async () => {
    const samples = sampleMeetings(SAMPLE_NOW);
    const away = { ...samples[2], state: "Unprocessed" as const };
    const meetings = samples.map((m, i) => (i === 2 ? away : m));
    const details = { [away.id]: { ...sampleDetail(away), audio_kept: true, recorded_elsewhere: true } };
    const { user } = renderPhone(createMockIpc({ now: SAMPLE_NOW, meetings, details }));
    await listLoaded();
    await user.click(within(main()).getAllByRole("button")[2]);
    await screen.findByRole("heading", { level: 1, name: away.title });
    await screen.findByRole("tab", { name: "Summary" });
    expect(screen.queryByText(PHONE_FINISH_INTRO)).toBeNull();
    expect(screen.queryByRole("button", { name: PHONE_FINISH })).toBeNull();
  });

  it("phone finish: a cleanup already running when the page opens shows as running, even on a settled-looking meeting", async () => {
    const timer = createManualTimer(SAMPLE_NOW);
    let view: PhoneFinishView = { finishing: true, problem: null, note: null };
    const asked: string[] = [];
    const finish: PhoneFinishIpc = {
      finishPhoneMeeting: () => Promise.reject(new Error("never pressed")),
      phoneMeetingFinish: async (meeting) => {
        asked.push(meeting);
        return view;
      },
    };
    const { user, calls } = renderPhone(createMockIpc({ now: SAMPLE_NOW }), timer, { finish });
    await listLoaded();
    const item = sampleMeetings(SAMPLE_NOW)[1];
    await user.click(within(main()).getAllByRole("button")[1]);
    expect(await screen.findByRole("status")).toHaveTextContent(PHONE_FINISHING);
    expect(asked).toEqual([item.id]);
    view = { finishing: false, problem: null, note: null };
    await act(async () => timer.advance(FINISHING_POLL_MS));
    await waitFor(() => expect(calls.filter((c) => c === "getMeeting")).toHaveLength(2));
    expect(screen.queryByRole("status")).toBeNull();
    // A Ready meeting offers nothing once its cleanup has ended.
    expect(screen.queryByRole("button", { name: PHONE_FINISH })).toBeNull();
  });

  it("phone finish: a meeting that records never shows a finish, even if Rust read it finishing", async () => {
    const timer = createManualTimer(SAMPLE_NOW);
    const asked: string[] = [];
    const finish: PhoneFinishIpc = {
      finishPhoneMeeting: () => Promise.reject(new Error("never pressed")),
      phoneMeetingFinish: async (meeting) => {
        asked.push(meeting);
        return { finishing: true, problem: null, note: null };
      },
    };
    const samples = sampleMeetings(SAMPLE_NOW);
    const meetings = samples.map((m, i) => (i === 1 ? { ...m, state: "Recording" as const } : m));
    const { user } = renderPhone(createMockIpc({ now: SAMPLE_NOW, meetings }), timer, { finish });
    await listLoaded();
    await user.click(within(main()).getAllByRole("button")[1]);
    await screen.findByRole("heading", { level: 1, name: samples[1].title });
    await screen.findByRole("tab", { name: "Summary" });
    await act(async () => timer.advance(FINISHING_POLL_MS * 2));
    expect(screen.queryByRole("status")).toBeNull();
    expect(screen.queryByText(PHONE_FINISHING)).toBeNull();
    expect(asked).toEqual([]);
  });

  it("phone finish: a left finish says so though its meeting reads Processing", async () => {
    const problem = "An invented account of a cleanup that was left.";
    const finish: PhoneFinishIpc = {
      finishPhoneMeeting: () => Promise.reject(new Error("never pressed")),
      phoneMeetingFinish: async () => ({ finishing: false, problem, note: null }),
    };
    const samples = sampleMeetings(SAMPLE_NOW);
    const meetings = samples.map((m, i) => (i === 1 ? { ...m, state: "Processing" as const } : m));
    const { user } = renderPhone(createMockIpc({ now: SAMPLE_NOW, meetings }), undefined, { finish });
    await listLoaded();
    await user.click(within(main()).getAllByRole("button")[1]);
    expect(await screen.findByText(problem)).toBeInTheDocument();
    // Not offered: the meeting does not read Unprocessed.
    expect(screen.queryByRole("button", { name: PHONE_FINISH })).toBeNull();
  });

  it("phone finish: a finish's note shows while it runs", async () => {
    const timer = createManualTimer(SAMPLE_NOW);
    const note = "An invented note about a speech library.";
    const meetings = sampleMeetings(SAMPLE_NOW).map((m, i) => (i === 1 ? { ...m, state: "Unprocessed" as const } : m));
    const { user } = renderPhone(createMockIpc({ now: SAMPLE_NOW, meetings }), timer, {
      finish: createMockPhoneFinish({ now: timer.now, note }),
    });
    await listLoaded();
    await user.click(within(main()).getAllByRole("button")[1]);
    await user.click(await screen.findByRole("button", { name: PHONE_FINISH }));
    expect(await screen.findByRole("status")).toHaveTextContent(PHONE_FINISHING);
    expect(screen.getByText(note)).toBeInTheDocument();
  });

  it("phone finish: the Finish button is a 48 px touch target", async () => {
    const meetings = sampleMeetings(SAMPLE_NOW).map((m, i) => (i === 1 ? { ...m, state: "Unprocessed" as const } : m));
    const { user } = renderPhone(createMockIpc({ now: SAMPLE_NOW, meetings }));
    await listLoaded();
    await user.click(within(main()).getAllByRole("button")[1]);
    const button = await screen.findByRole("button", { name: PHONE_FINISH });
    const exportButton = screen.getByRole("button", { name: PHONE_EXPORT });
    // The same touch class as Export.
    expect(button.className).toBe(exportButton.className);
  });

  it("phone shell: Today and Yesterday rows show the time only, older groups keep the date", async () => {
    const [a, b, c] = sampleMeetings(SAMPLE_NOW);
    const meetings: MeetingListItem[] = [
      { ...a, started_at_ms: at(10, 3, 10, 15), duration_ms: 30 * 60_000 },
      { ...b, started_at_ms: at(10, 2, 16, 40), duration_ms: 45 * 60_000 },
      { ...c, started_at_ms: at(9, 28, 9, 0), duration_ms: 20 * 60_000 },
    ];
    renderPhone(createMockIpc({ meetings }), createManualTimer(TUESDAY_NOON));
    await listLoaded();
    const line = (group: string) =>
      within(within(main()).getByRole("list", { name: group }))
        .getAllByRole("button")
        .map((b) => b.lastElementChild?.textContent);
    expect(line("Today")).toEqual(["10:15 · 30 min"]);
    expect(line("Yesterday")).toEqual(["16:40 · 45 min"]);
    expect(line("Last week")).toEqual(["28 Oct 2026 09:00 · 20 min"]);
  });

  it("phone damage: the banner in the phone's words opens Details over the page, Back closes it, and Dismiss hides the banner", async () => {
    const pressed: (() => void)[] = [];
    const backButton: BackButton = (onBack) => {
      pressed.push(onBack);
      return () => {};
    };
    const base = createMockIpc({ now: SAMPLE_NOW, damaged: { counts: { meetings: 1 }, syncOn: true } });
    const { user, calls } = renderPhone(base, undefined, { backButton });
    await listLoaded();
    // The banner: the phone's words, never the computer's, at the phone's touch size.
    const bar = await within(main()).findByRole("status");
    expect(within(bar).getByText(PHONE_DAMAGED_COPY.banner)).toBeInTheDocument();
    expect(PHONE_DAMAGED_COPY.banner).not.toBe(DAMAGED_COPY.banner);
    expect(screen.queryByText(DAMAGED_COPY.banner)).toBeNull();
    expect(phoneShellSource).toContain("className={mergeClasses(styles.note, styles.dialogTouch)}");
    // Details lists the damaged meeting; Back closes it first.
    expect(pressed).toEqual([]);
    await user.click(within(bar).getByRole("button", { name: PHONE_DAMAGED_COPY.details_button }));
    const dialog = await screen.findByRole("dialog");
    expect(await within(dialog).findByText(PHONE_DAMAGED_COPY.kinds.meetings.one)).toBeInTheDocument();
    expect(within(dialog).getByText(PHONE_DAMAGED_COPY.repair_intro)).toBeInTheDocument();
    expect(calls).toContain("damagedItems");
    await waitFor(() => expect(pressed).toHaveLength(1));
    act(() => pressed[0]());
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    // Dismiss hides the banner, tells Rust, and puts focus on the page (the button is gone).
    await user.click(within(main()).getByRole("button", { name: PHONE_DAMAGED_COPY.dismiss }));
    await waitFor(() => expect(within(main()).queryByText(PHONE_DAMAGED_COPY.banner)).toBeNull());
    expect(calls).toContain("dismissDamageBanner");
    await waitFor(() => expect(document.activeElement).toBe(main()));
  });

  it("phone damage: Back after a Repair healed everything puts focus on the page", async () => {
    const pressed: (() => void)[] = [];
    const backButton: BackButton = (onBack) => {
      pressed.push(onBack);
      return () => {};
    };
    const timer = createManualTimer(SAMPLE_NOW);
    const base = createMockIpc({ now: SAMPLE_NOW, timer, damaged: { counts: { meetings: 1 }, syncOn: true } });
    const { user } = renderPhone(base, timer, { backButton });
    await listLoaded();
    await user.click(await within(main()).findByRole("button", { name: PHONE_DAMAGED_COPY.details_button }));
    const dialog = await screen.findByRole("dialog");
    await waitFor(() => expect(pressed).toHaveLength(1));
    await user.click(await within(dialog).findByRole("button", { name: PHONE_DAMAGED_COPY.repair_button }));
    act(() => timer.advance(MOCK_REPAIR_STEP_MS));
    act(() => timer.advance(MOCK_REPAIR_STEP_MS));
    await within(dialog).findByText(PHONE_DAMAGED_COPY.result_none);
    await waitFor(() => expect(within(main()).queryByText(PHONE_DAMAGED_COPY.banner)).toBeNull());
    // Back was registered when Details opened, before the banner went.
    expect(pressed).toHaveLength(1);
    act(() => pressed[0]());
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    await waitFor(() => expect(document.activeElement).toBe(main()));
  });

  it("phone damage: Details closed after a Repair healed everything puts focus on the page", async () => {
    const timer = createManualTimer(SAMPLE_NOW);
    const base = createMockIpc({ now: SAMPLE_NOW, timer, damaged: { counts: { meetings: 1 }, syncOn: true } });
    const { user } = renderPhone(base, timer);
    await listLoaded();
    await user.click(await within(main()).findByRole("button", { name: PHONE_DAMAGED_COPY.details_button }));
    const dialog = await screen.findByRole("dialog");
    await user.click(await within(dialog).findByRole("button", { name: PHONE_DAMAGED_COPY.repair_button }));
    act(() => timer.advance(MOCK_REPAIR_STEP_MS));
    act(() => timer.advance(MOCK_REPAIR_STEP_MS));
    await within(dialog).findByText(PHONE_DAMAGED_COPY.result_none);
    // The banner went while Details was open: its Details button, the dialog's restore target,
    // is gone.
    await waitFor(() => expect(within(main()).queryByText(PHONE_DAMAGED_COPY.banner)).toBeNull());
    await user.click(within(dialog).getByRole("button", { name: PHONE_DAMAGED_COPY.close }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    await waitFor(() => expect(document.activeElement).toBe(main()));
  });

  it("phone damage: with nothing damaged no banner shows", async () => {
    renderPhone();
    await listLoaded();
    expect(within(main()).queryByText(PHONE_DAMAGED_COPY.banner)).toBeNull();
    expect(within(main()).queryByRole("button", { name: PHONE_DAMAGED_COPY.details_button })).toBeNull();
  });

  it("phone shell: the hardware Back closes an open meeting and is left to Android on the list", async () => {
    const pressed: (() => void)[] = [];
    let stops = 0;
    const backButton: BackButton = (onBack) => {
      pressed.push(onBack);
      return () => {
        stops += 1;
      };
    };
    const { user } = renderPhone(undefined, undefined, { backButton });
    await listLoaded();
    // On the list nothing listens: Android does what it normally does.
    expect(pressed).toEqual([]);
    const first = sampleMeetings(SAMPLE_NOW)[1];
    await user.click(within(main()).getByRole("button", { name: new RegExp(`^${first.title}`) }));
    await screen.findByRole("heading", { level: 1, name: first.title });
    expect(pressed).toHaveLength(1);
    expect(stops).toBe(0);
    act(() => pressed[0]());
    expect(await screen.findByRole("heading", { level: 1, name: "Meetings" })).toBeInTheDocument();
    expect(stops).toBe(1);
    await listLoaded();
    // The on-screen arrow releases it too.
    await user.click(within(main()).getByRole("button", { name: new RegExp(`^${first.title}`) }));
    await screen.findByRole("heading", { level: 1, name: first.title });
    expect(pressed).toHaveLength(2);
    await user.click(screen.getByRole("button", { name: "Back to meetings" }));
    await screen.findByRole("heading", { level: 1, name: "Meetings" });
    expect(stops).toBe(2);
    // A meeting left open under another tab gives the button back to Android.
    await listLoaded();
    await user.click(within(main()).getByRole("button", { name: new RegExp(`^${first.title}`) }));
    await screen.findByRole("heading", { level: 1, name: first.title });
    await user.click(within(nav()).getByRole("button", { name: "Settings" }));
    expect(stops).toBe(3);
    expect(pressed).toHaveLength(3);
  });

  it("phone shell: a meeting reopens on the tab last used", async () => {
    const { user } = renderPhone();
    await listLoaded();
    const [, first, second] = sampleMeetings(SAMPLE_NOW);
    await user.click(within(main()).getByRole("button", { name: new RegExp(`^${first.title}`) }));
    expect(screen.getByRole("tab", { name: "Summary" })).toHaveAttribute("aria-selected", "true");
    await user.click(screen.getByRole("tab", { name: "Transcript" }));
    await user.click(screen.getByRole("button", { name: "Back to meetings" }));
    await listLoaded();
    await user.click(within(main()).getByRole("button", { name: new RegExp(`^${second.title}`) }));
    expect(await screen.findByRole("heading", { level: 1, name: second.title })).toBeInTheDocument();
    expect(screen.getByRole("tab", { name: "Transcript" })).toHaveAttribute("aria-selected", "true");
    await user.click(screen.getByRole("tab", { name: "Summary" }));
    await user.click(screen.getByRole("button", { name: "Back to meetings" }));
    await listLoaded();
    await user.click(within(main()).getByRole("button", { name: new RegExp(`^${first.title}`) }));
    expect(screen.getByRole("tab", { name: "Summary" })).toHaveAttribute("aria-selected", "true");
  });

  it("phone shell: Settings shows the app's version", async () => {
    const { user } = renderPhone(createMockIpc({ now: SAMPLE_NOW, appInfo: { version: "9.8.7", data_dir: "" } }));
    await listLoaded();
    await user.click(within(nav()).getByRole("button", { name: "Settings" }));
    const about = within(main()).getByRole("region", { name: "About" });
    expect(await within(about).findByText("Version 9.8.7")).toBeInTheDocument();
    expect(within(about).getByText(PHONE_ABOUT)).toBeInTheDocument();
  });

  it("phone shell: Settings opens the third-party notices and Back closes them", async () => {
    const pressed: (() => void)[] = [];
    let stops = 0;
    const backButton: BackButton = (onBack) => {
      pressed.push(onBack);
      return () => {
        stops += 1;
      };
    };
    const { user, calls } = renderPhone(undefined, undefined, { backButton });
    await listLoaded();
    await user.click(within(nav()).getByRole("button", { name: "Settings" }));
    const about = within(main()).getByRole("region", { name: "About" });
    // Nothing is read until the notices are asked for.
    expect(calls).not.toContain("thirdPartyNotices");
    expect(pressed).toEqual([]);
    await user.click(within(about).getByRole("button", { name: PHONE_NOTICES }));
    expect(await screen.findByRole("heading", { level: 1, name: PHONE_NOTICES })).toBeInTheDocument();
    expect(within(main()).getByText(PHONE_NOTICES_INTRO)).toBeInTheDocument();
    const text = await within(main()).findByRole("document", { name: PHONE_NOTICES });
    // The whole text as the APK holds it, line breaks kept.
    expect(text.textContent).toBe(MOCK_NOTICES);
    expect(calls.filter((c) => c === "thirdPartyNotices")).toHaveLength(1);
    // The Android Back closes them, back on Settings.
    expect(pressed).toHaveLength(1);
    act(() => pressed[0]());
    expect(await screen.findByRole("heading", { level: 1, name: "Settings" })).toBeInTheDocument();
    expect(stops).toBe(1);
    // The on-screen arrow too.
    await user.click(within(main()).getByRole("button", { name: PHONE_NOTICES }));
    await screen.findByRole("heading", { level: 1, name: PHONE_NOTICES });
    await user.click(screen.getByRole("button", { name: "Back to Settings" }));
    expect(await screen.findByRole("heading", { level: 1, name: "Settings" })).toBeInTheDocument();
    expect(stops).toBe(2);
    // Settings pressed again goes back from the notices, as Meetings does from a meeting.
    await user.click(within(main()).getByRole("button", { name: PHONE_NOTICES }));
    await screen.findByRole("heading", { level: 1, name: PHONE_NOTICES });
    await user.click(within(nav()).getByRole("button", { name: "Settings" }));
    expect(await screen.findByRole("heading", { level: 1, name: "Settings" })).toBeInTheDocument();
    expect(stops).toBe(3);
  });

  it("phone shell: notices that cannot be read say so and can be read again", async () => {
    const refusal = { kind: "notices_unreadable", message: "Invented: the notices could not be read.", retryable: true };
    let fails = true;
    const base = createMockPhoneAbout();
    const about: PhoneAboutIpc = {
      thirdPartyNotices: () => (fails ? Promise.reject(new IpcFailure(refusal)) : base.thirdPartyNotices()),
    };
    const { user } = renderPhone(undefined, undefined, { about });
    await listLoaded();
    await user.click(within(nav()).getByRole("button", { name: "Settings" }));
    await user.click(within(main()).getByRole("button", { name: PHONE_NOTICES }));
    expect(await within(main()).findByText(refusal.message)).toBeInTheDocument();
    expect(within(main()).queryByRole("document", { name: PHONE_NOTICES })).toBeNull();
    fails = false;
    await user.click(within(main()).getByRole("button", { name: "Try again" }));
    const text = await within(main()).findByRole("document", { name: PHONE_NOTICES });
    expect(text.textContent).toBe(MOCK_NOTICES);
    expect(within(main()).queryByText(refusal.message)).toBeNull();
  });

  it("phone shell: Settings chooses the Obsidian vault folder, shows its name and clears it", async () => {
    const { user, calls } = renderPhone();
    await listLoaded();
    await user.click(within(nav()).getByRole("button", { name: "Settings" }));
    const vault = within(main()).getByRole("region", { name: "Obsidian vault" });
    expect(within(vault).getByText(PHONE_VAULT_INTRO)).toBeInTheDocument();
    expect(await within(vault).findByText(PHONE_VAULT_NONE)).toBeInTheDocument();
    expect(within(vault).getAllByRole("button").map((b) => b.textContent)).toEqual([PHONE_VAULT_CHOOSE]);
    await user.click(within(vault).getByRole("button", { name: PHONE_VAULT_CHOOSE }));
    expect(await within(vault).findByText(vaultFolderLine(MOCK_PICKED_FOLDER))).toBeInTheDocument();
    expect(within(vault).queryByText(PHONE_VAULT_NONE)).toBeNull();
    expect(within(vault).queryByText(PHONE_VAULT_LOST)).toBeNull();
    expect(within(vault).getAllByRole("button").map((b) => b.textContent)).toEqual([
      PHONE_VAULT_CHOOSE,
      PHONE_VAULT_CLEAR,
    ]);
    await user.click(within(vault).getByRole("button", { name: PHONE_VAULT_CLEAR }));
    expect(await within(vault).findByText(PHONE_VAULT_NONE)).toBeInTheDocument();
    expect(within(vault).queryByText(vaultFolderLine(MOCK_PICKED_FOLDER))).toBeNull();
    expect(calls.filter((c) => /PhoneVault$|^phoneVault$/.test(c))).toEqual([
      "phoneVault",
      "choosePhoneVault",
      "clearPhoneVault",
    ]);
  });

  it("phone shell: a closed folder picker changes nothing", async () => {
    const { user } = renderPhone(undefined, undefined, {
      vault: createMockPhoneVault({ chosen: { name: "Notes", usable: true }, picks: null }),
    });
    await listLoaded();
    await user.click(within(nav()).getByRole("button", { name: "Settings" }));
    const vault = within(main()).getByRole("region", { name: "Obsidian vault" });
    await user.click(await within(vault).findByRole("button", { name: PHONE_VAULT_CHOOSE }));
    expect(within(vault).getByText(vaultFolderLine("Notes"))).toBeInTheDocument();
    expect(within(vault).getAllByRole("button").map((b) => b.textContent)).toEqual([
      PHONE_VAULT_CHOOSE,
      PHONE_VAULT_CLEAR,
    ]);
  });

  it("phone shell: a vault folder that can no longer be written to says so plainly", async () => {
    const { user } = renderPhone(undefined, undefined, {
      vault: createMockPhoneVault({ chosen: { name: "Notes", usable: false } }),
    });
    await listLoaded();
    await user.click(within(nav()).getByRole("button", { name: "Settings" }));
    const vault = within(main()).getByRole("region", { name: "Obsidian vault" });
    expect(await within(vault).findByText(PHONE_VAULT_LOST)).toBeInTheDocument();
    expect(within(vault).getByText(vaultFolderLine("Notes"))).toBeInTheDocument();
    // Choosing a folder again clears the note.
    await user.click(within(vault).getByRole("button", { name: PHONE_VAULT_CHOOSE }));
    await within(vault).findByText(vaultFolderLine(MOCK_PICKED_FOLDER));
    expect(within(vault).queryByText(PHONE_VAULT_LOST)).toBeNull();
  });

  it("phone shell: a refused vault folder shows the phone's words and keeps the folder", async () => {
    const refusal = { kind: "vault_folder", message: "An invented refusal.", retryable: false };
    const base = createMockPhoneVault({ chosen: { name: "Notes", usable: true } });
    const { user } = renderPhone(undefined, undefined, {
      vault: { ...base, choosePhoneVault: () => Promise.reject(new IpcFailure(refusal)) },
    });
    await listLoaded();
    await user.click(within(nav()).getByRole("button", { name: "Settings" }));
    const vault = within(main()).getByRole("region", { name: "Obsidian vault" });
    await user.click(await within(vault).findByRole("button", { name: PHONE_VAULT_CHOOSE }));
    expect(await within(vault).findByText(refusal.message)).toBeInTheDocument();
    expect(within(vault).getByText(vaultFolderLine("Notes"))).toBeInTheDocument();
  });

  it("phone shell: the vault part's buttons are 48 px touch targets", async () => {
    const { user } = renderPhone(undefined, undefined, {
      vault: createMockPhoneVault({ chosen: { name: "Notes", usable: true } }),
    });
    await listLoaded();
    await user.click(within(nav()).getByRole("button", { name: "Settings" }));
    const vault = within(main()).getByRole("region", { name: "Obsidian vault" });
    await within(vault).findByText(vaultFolderLine("Notes"));
    const buttons = within(vault).getAllByRole("button");
    expect(buttons).toHaveLength(2);
    for (const button of buttons) {
      const style = getComputedStyle(button);
      expect(style.minHeight).toBe("48px");
      expect(style.minWidth).toBe("48px");
    }
  });

  it("phone shell: a vault folder read that fails still offers Choose folder, with the error", async () => {
    const refusal = { kind: "internal", message: "An invented read failure.", retryable: true };
    const base = createMockPhoneVault();
    const { user } = renderPhone(undefined, undefined, {
      vault: { ...base, phoneVault: () => Promise.reject(new IpcFailure(refusal)) },
    });
    await listLoaded();
    await user.click(within(nav()).getByRole("button", { name: "Settings" }));
    const vault = within(main()).getByRole("region", { name: "Obsidian vault" });
    expect(await within(vault).findByText(refusal.message)).toBeInTheDocument();
    // Nothing is claimed about the folder, and choosing one still works.
    expect(within(vault).queryByText(PHONE_VAULT_NONE)).toBeNull();
    expect(within(vault).getAllByRole("button").map((b) => b.textContent)).toEqual([PHONE_VAULT_CHOOSE]);
    await user.click(within(vault).getByRole("button", { name: PHONE_VAULT_CHOOSE }));
    expect(await within(vault).findByText(vaultFolderLine(MOCK_PICKED_FOLDER))).toBeInTheDocument();
    expect(within(vault).queryByText(refusal.message)).toBeNull();
  });

  it("phone shell: the chosen folder is shown as a value in body text, not as a heading", async () => {
    const { user } = renderPhone(undefined, undefined, {
      vault: createMockPhoneVault({ chosen: { name: "Notes", usable: true } }),
    });
    await listLoaded();
    await user.click(within(nav()).getByRole("button", { name: "Settings" }));
    const vault = within(main()).getByRole("region", { name: "Obsidian vault" });
    const line = await within(vault).findByText("Folder: Notes");
    expect(line).toHaveClass("fui-Body1");
    expect(within(vault).getAllByRole("heading").map((h) => h.textContent)).toEqual(["Obsidian vault"]);
  });

  it("phone shell: the detail says when its summary is out of date or kept private", async () => {
    const item = sampleMeetings(SAMPLE_NOW)[1];
    const open = async (data: Parameters<typeof createMockIpc>[0]) => {
      const { user } = renderPhone(createMockIpc({ now: SAMPLE_NOW, ...data }));
      await listLoaded();
      await user.click(within(main()).getByRole("button", { name: new RegExp(`^${item.title}`) }));
      await screen.findByRole("heading", { name: "TL;DR" });
      const text = main().textContent ?? "";
      cleanup();
      return text;
    };
    const plain = await open({});
    for (const note of [PHONE_STALE_TRANSCRIPT, PHONE_STALE_NAMES, PHONE_KEPT_LOCAL]) expect(plain).not.toContain(note);

    const stale = await open({ details: { [item.id]: { ...sampleDetail(item), summary_stale: true } } });
    expect(stale).toContain(PHONE_STALE_TRANSCRIPT);
    expect(stale).not.toContain(PHONE_STALE_NAMES);
    expect(stale).not.toContain(PHONE_KEPT_LOCAL);

    const names = await open({
      details: { [item.id]: { ...sampleDetail(item), summary_stale: true, summary_stale_names: true } },
    });
    expect(names).toContain(PHONE_STALE_NAMES);
    expect(names).not.toContain(PHONE_STALE_TRANSCRIPT);

    const kept = await open({ keptLocal: [item.id] });
    expect(PHONE_KEPT_LOCAL).toBe("Kept private: summarised only on your own devices.");
    expect(kept).toContain("Kept private: summarised only on your own devices.");
    expect(kept).not.toContain(PHONE_STALE_TRANSCRIPT);
    // Nothing to press: the desktop's Re-summarise and Allow stay there.
    for (const t of [stale, names, kept]) expect(t).not.toMatch(/Re-summarise|Allow|Let /);
  });

  it("phone shell: Record is the raised round button in the middle of the bar", async () => {
    const { user } = renderPhone();
    await listLoaded();
    const tabs = within(nav()).getAllByRole("button");
    expect(tabs.map((t) => t.textContent)).toEqual(["Meetings", "Record", "Settings"]);
    const record = within(nav()).getByRole("button", { name: "Record" });
    expect(record).toHaveAttribute("data-centre", "true");
    const round = record.querySelector("[data-centre-circle]");
    if (round === null) throw new Error("Record has no round button");
    // The circle is the designed 64 px (above the 48 px touch target), raised by the rise.
    const rules = ruleStyles(round);
    expect(rules.position).toBe("absolute");
    expect(rules.width).toBe(CIRCLE_SIZE);
    expect(rules.height).toBe(CIRCLE_SIZE);
    expect(rules.top).toBe(`-${CIRCLE_RISE}`);
    // The label fits in what the column keeps under the circle: 56 px less the circle's
    // 64 - 28 inside it leaves 20 px for its line and the bottom padding.
    const button = ruleStyles(record);
    expect(button.minHeight).toBe("56px");
    const label = record.lastElementChild;
    if (label === null) throw new Error("Record has no label");
    const lineHeight = parseFloat(themeValue(button.lineHeight));
    const padding = parseFloat(themeValue(button.paddingBottom));
    expect(lineHeight + padding).toBeLessThanOrEqual(56 - (parseFloat(CIRCLE_SIZE) - parseFloat(CIRCLE_RISE)));
    // The bar keeps clear of the phone's gesture area and rounded edges. jsdom's CSSOM drops
    // `env()` values, so the bar's own style block is read from the source.
    const tabsBlock = /\n  tabs: \{([^}]*)\}/.exec(phoneShellSource)?.[1] ?? "";
    expect(tabsBlock).toContain('paddingBottom: "env(safe-area-inset-bottom)"');
    expect(tabsBlock).toContain('paddingLeft: "env(safe-area-inset-left)"');
    expect(tabsBlock).toContain('paddingRight: "env(safe-area-inset-right)"');    await user.click(record);
    expect(record).toHaveAttribute("aria-current", "page");
    expect(within(main()).getByText(RECORD_KEPT)).toBeInTheDocument();
  });

  it("phone shell: every scrolling page keeps the circle's rise of room at its end", async () => {
    renderPhone();
    await listLoaded();
    const page = ruleStyles(main()).paddingBottom;
    expect(page).toContain(CIRCLE_RISE);
    expect(page).toMatch(/^calc\(.+\+ 28px\)$/);
  });

  it("phone shell: the kept note waits while another computer writes the summary, and shows beside the stale one", async () => {
    const item = sampleMeetings(SAMPLE_NOW)[1];
    const open = async (data: Parameters<typeof createMockIpc>[0]) => {
      const { user } = renderPhone(createMockIpc({ now: SAMPLE_NOW, ...data }));
      await listLoaded();
      await user.click(within(main()).getByRole("button", { name: new RegExp(`^${item.title}`) }));
      await screen.findByRole("heading", { name: "TL;DR" });
      const text = main().textContent ?? "";
      cleanup();
      return text;
    };
    const waiting = await open({
      keptLocal: [item.id],
      details: { [item.id]: { ...sampleDetail(item), kept_local: { writer: null }, waiting_for: "Your other computer" } },
    });
    expect(waiting).not.toContain(PHONE_KEPT_LOCAL);
    const both = await open({
      keptLocal: [item.id],
      details: { [item.id]: { ...sampleDetail(item), summary_stale: true } },
    });
    expect(both).toContain(PHONE_STALE_TRANSCRIPT);
    expect(both).toContain("Kept private: summarised only on your own devices.");
  });

  // ---- the Speakers tab (T10.2c) ----

  /** The phone over a mock whose speaker commands are spies, opened on the second sample
   * meeting's Speakers tab. */
  async function openSpeakers(data: Parameters<typeof createMockIpc>[0] = {}) {
    const base = createMockIpc({ now: SAMPLE_NOW, ...data });
    const spies = {
      listPersons: vi.spyOn(base, "listPersons"),
      linkSpeaker: vi.spyOn(base, "linkSpeaker"),
      saveVoice: vi.spyOn(base, "saveVoice"),
      ignoreSpeaker: vi.spyOn(base, "ignoreSpeaker"),
      unignoreSpeaker: vi.spyOn(base, "unignoreSpeaker"),
      notThisPerson: vi.spyOn(base, "notThisPerson"),
      speakerSample: vi.spyOn(base, "speakerSample"),
    };
    const rendered = renderPhone(base);
    await listLoaded();
    const item = sampleMeetings(SAMPLE_NOW)[1];
    await rendered.user.click(within(main()).getByRole("button", { name: new RegExp(`^${item.title}`) }));
    await rendered.user.click(await screen.findByRole("tab", { name: "Speakers" }));
    await screen.findByRole("complementary", { name: "Speakers" });
    return { ...rendered, spies, meeting: item.id };
  }

  it("phone speakers: the tab shows the voices with Play, and Play asks for the voice's clip", async () => {
    const { user, spies, meeting } = await openSpeakers();
    expect(spies.listPersons).toHaveBeenCalled();
    const need = screen.getByRole("region", { name: "Need a name" });
    expect(within(need).getByRole("listitem", { name: "Speaker 2" })).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Play a sample of Speaker 2" }));
    expect(spies.speakerSample).toHaveBeenCalledWith(meeting, SAMPLE_SPEAKERS.second);
    // The desktop's extras stay there: no Close, no Manage people, no "This is me".
    expect(screen.queryByRole("button", { name: "Close Speakers" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Manage people" })).toBeNull();
    expect(screen.queryByRole("button", { name: "This is me" })).toBeNull();
  });

  it("phone speakers: a voice whose clip is not on this phone says so", async () => {
    const base = createMockIpc({ now: SAMPLE_NOW });
    vi.spyOn(base, "speakerSample").mockResolvedValue(null);
    const { user } = renderPhone(base);
    await listLoaded();
    await user.click(within(main()).getAllByRole("button")[1]);
    await user.click(await screen.findByRole("tab", { name: "Speakers" }));
    await user.click(await screen.findByRole("button", { name: "Play a sample of Speaker 2" }));
    const row = screen.getByRole("listitem", { name: "Speaker 2" });
    expect(await within(row).findByText("Audio no longer kept")).toBeInTheDocument();
  });

  it("phone speakers: a meeting another device recorded says so, and Save says where to save the voice", async () => {
    const item = sampleMeetings(SAMPLE_NOW)[1];
    const { user, spies } = await openSpeakers({
      details: { [item.id]: { ...sampleDetail(item), audio_kept: false, recorded_elsewhere: true } },
      rememberOutcomes: { [SAMPLE_SPEAKERS.second]: "RecordedElsewhere" },
    });
    const row = screen.getByRole("listitem", { name: "Speaker 2" });
    expect(within(row).getByText(RECORDED_ELSEWHERE_COPY.recorded_elsewhere)).toBeInTheDocument();
    expect(screen.queryByText(RECORDED_ELSEWHERE_COPY.no_audio_here)).toBeNull();
    expect(screen.getByRole("button", { name: "Play a sample of Speaker 2" })).toBeDisabled();
    await user.type(screen.getByRole("combobox", { name: "Name of Speaker 2" }), "Jo Park{Enter}");
    expect(spies.saveVoice).toHaveBeenCalled();
    expect(
      await screen.findByText(RECORDED_ELSEWHERE_COPY.saved_recorded_elsewhere.replace("{name}", () => "Jo Park")),
    ).toBeInTheDocument();
  });
  it("phone speakers: Save saves the voice, by button and by Enter, in the desktop's words", async () => {
    const { user, spies, meeting } = await openSpeakers();
    const field = screen.getByRole("combobox", { name: "Name of Speaker 2" });
    await user.type(field, "Tom");
    await user.click(await screen.findByRole("option", { name: /^Tom Reid/ }));
    const save = screen.getByRole("button", { name: "Save Speaker 2" });
    expect(save).toBeEnabled();
    await user.click(save);
    await waitFor(() => expect(spies.saveVoice).toHaveBeenCalledTimes(1));
    const [savedIn, savedVoice, choice] = spies.saveVoice.mock.calls[0];
    expect([savedIn, savedVoice]).toEqual([meeting, SAMPLE_SPEAKERS.second]);
    const result = await spies.saveVoice.mock.results[0].value;
    expect(await screen.findByText(savedVoiceText(null, choiceName(choice, samplePersons()), result))).toBeInTheDocument();
    // Enter saves too; a name already on the track never makes the voices one: merging stays on
    // the desktop.
    await user.type(screen.getByRole("combobox", { name: "Name of Speaker 3" }), "Priya Shah{Enter}");
    await waitFor(() => expect(spies.saveVoice).toHaveBeenCalledTimes(2));
    expect(spies.saveVoice.mock.calls[1][1]).toBe(SAMPLE_SPEAKERS.third);
    expect(screen.queryByText(/become one/)).toBeNull();
    expect(spies.linkSpeaker).not.toHaveBeenCalled();
  });
  it("phone speakers: the user's own name never points at This is me, which the phone does not offer", async () => {
    // A voice the desktop would offer "This is me" for (an in-room meeting).
    const item = sampleMeetings(SAMPLE_NOW)[1];
    const detail = sampleDetail(item);
    const speakers = detail.speakers.map((s) => (s.id === SAMPLE_SPEAKERS.second ? { ...s, can_mark_me: true } : s));
    const { user } = await openSpeakers({ details: { [item.id]: { ...detail, speakers } } });
    await user.type(screen.getByRole("combobox", { name: "Name of Speaker 2" }), "Casey");
    expect(screen.getByText(ownNameHint(samplePersons()[0], false))).toBeInTheDocument();
    expect(screen.queryByText(/This is me/)).toBeNull();
  });

  it("phone speakers: Ignore, then Stop ignoring", async () => {
    const { user, spies, meeting } = await openSpeakers();
    const row = screen.getByRole("listitem", { name: "Speaker 2" });
    await user.click(within(row).getByRole("button", { name: "Ignore" }));
    expect(spies.ignoreSpeaker).toHaveBeenCalledWith(meeting, SAMPLE_SPEAKERS.second);
    await user.click(await screen.findByRole("button", { name: /^Ignored/ }));
    await user.click(await screen.findByRole("button", { name: "Stop ignoring" }));
    expect(spies.unignoreSpeaker).toHaveBeenCalledWith(meeting, SAMPLE_SPEAKERS.second);
  });

  it("phone speakers: a named voice offers Not <name> and a name change that links", async () => {
    const { user, spies, meeting } = await openSpeakers();
    await user.click(screen.getByRole("button", { name: /^Named/ }));
    await user.click(await screen.findByRole("button", { name: "Change name of Priya Shah" }));
    const field = screen.getByRole("combobox", { name: "Name of Priya Shah" });
    await user.clear(field);
    await user.type(field, "Priya Shaw");
    await user.click(screen.getByRole("button", { name: "Save name of Priya Shah" }));
    expect(spies.linkSpeaker).toHaveBeenCalledWith(meeting, SAMPLE_SPEAKERS.priya, { kind: "New", name: "Priya Shaw" });
    await user.click(await screen.findByRole("button", { name: "Not Priya Shaw" }));
    expect(spies.notThisPerson).toHaveBeenCalledWith(meeting, SAMPLE_SPEAKERS.priya);
    // What it did, in the agreed voice sample copy.
    expect(await screen.findByText(VOICE_SAMPLE_COPY.not_otherwise)).toBeInTheDocument();
  });

  it("phone speakers: a refused change shows the refusal and keeps what was typed", async () => {
    const base = createMockIpc({ now: SAMPLE_NOW });
    vi.spyOn(base, "linkSpeaker").mockRejectedValue(
      new IpcFailure({ kind: "invalid_name", message: "Names can be up to 100 characters long.", retryable: false }),
    );
    const { user } = renderPhone(base);
    await listLoaded();
    await user.click(within(main()).getAllByRole("button")[1]);
    await user.click(await screen.findByRole("tab", { name: "Speakers" }));
    await user.click(await screen.findByRole("button", { name: /^Named/ }));
    await user.click(await screen.findByRole("button", { name: "Change name of Priya Shah" }));
    const field = screen.getByRole("combobox", { name: "Name of Priya Shah" });
    await user.clear(field);
    await user.type(field, "Dana Kowal");
    await user.click(screen.getByRole("button", { name: "Save name of Priya Shah" }));
    expect(await screen.findByText("Names can be up to 100 characters long.")).toBeInTheDocument();
    expect(field).toHaveValue("Dana Kowal");
  });
  it("phone speakers: every control of the tab is a 48 px touch target", async () => {
    await openSpeakers();
    const panel = screen.getByRole("complementary", { name: "Speakers" });
    // The phone's rules are descendant selectors (`.page button`, `.page .fui-Combobox`), which
    // outrank Fluent's one-class rules in a browser; jsdom applies no cascade, so the rule is
    // looked up by its form.
    const phoneMinHeight = (el: Element) => {
      let found = "";
      for (const sheet of Array.from(document.styleSheets)) {
        for (const rule of Array.from(sheet.cssRules)) {
          if (!(rule instanceof CSSStyleRule) || !rule.selectorText.includes(" ")) continue;
          if (rule.style.minHeight !== "" && el.matches(rule.selectorText)) found = rule.style.minHeight;
        }
      }
      return found;
    };
    const buttons = Array.from(panel.querySelectorAll("button"));
    expect(buttons.length).toBeGreaterThan(3);
    for (const b of buttons) expect(phoneMinHeight(b)).toBe("48px");
    const fields = Array.from(panel.querySelectorAll(".fui-Combobox"));
    expect(fields.length).toBe(2);
    for (const c of fields) expect(phoneMinHeight(c)).toBe("48px");
  });

  it("phone speakers: the touch rules are the phone's, the shared panel draws its own size", () => {
    // The shared panel exposes no phone sizes (AGENTS: touch rules stay in PhoneShell.tsx).
    expect(speakersPanelSource).not.toMatch(/48px|TOUCH/);
  });

  it("phone speakers: changes wait while the meeting records or its work after recording runs", async () => {
    // The list says Processing; the detail is the settled sample's, so only the state differs.
    const samples = sampleMeetings(SAMPLE_NOW);
    const meetings = samples.map((m, i) => (i === 1 ? { ...m, state: "Processing" as const } : m));
    const details = { [samples[1].id]: sampleDetail(samples[1]) };
    const { user } = renderPhone(createMockIpc({ now: SAMPLE_NOW, meetings, details }));
    await listLoaded();
    await user.click(within(main()).getAllByRole("button")[1]);
    await user.click(await screen.findByRole("tab", { name: "Speakers" }));
    const row = await screen.findByRole("listitem", { name: "Speaker 2" });
    expect(screen.getByText(SPEAKERS_LOCKED_NOTE)).toBeInTheDocument();
    expect(within(row).getByRole("button", { name: "Ignore" })).toBeDisabled();
    expect(within(row).getByRole("combobox", { name: "Name of Speaker 2" })).toBeDisabled();
    // Playing a voice never waits.
    expect(within(row).getByRole("button", { name: "Play a sample of Speaker 2" })).toBeEnabled();
    await user.click(screen.getByRole("button", { name: /^Named/ }));
    expect(await screen.findByRole("button", { name: "Not Priya Shah" })).toBeDisabled();
  });

  it("phone speakers: changes wait while the meeting has not finished on another device (T10.8h)", async () => {
    const samples = sampleMeetings(SAMPLE_NOW);
    const meetings = samples.map((m, i) =>
      i === 1 ? { ...m, state: "UnfinishedElsewhere" as const, duration_ms: null } : m,
    );
    const details = { [samples[1].id]: { ...sampleDetail(samples[1]), recorded_elsewhere: true } };
    const { user } = renderPhone(createMockIpc({ now: SAMPLE_NOW, meetings, details }));
    await listLoaded();
    await user.click(within(main()).getAllByRole("button")[1]);
    await user.click(await screen.findByRole("tab", { name: "Speakers" }));
    const row = await screen.findByRole("listitem", { name: "Speaker 2" });
    expect(screen.getByText(UNFINISHED_ELSEWHERE_COPY.page)).toBeInTheDocument();
    expect(screen.queryByText(SPEAKERS_LOCKED_NOTE)).toBeNull();
    expect(within(row).getByRole("button", { name: "Ignore" })).toBeDisabled();
    expect(within(row).getByRole("combobox", { name: "Name of Speaker 2" })).toBeDisabled();
    await user.click(screen.getByRole("button", { name: /^Named/ }));
    expect(await screen.findByRole("button", { name: "Not Priya Shah" })).toBeDisabled();
    // The phone deletes no meeting at all: nothing there to refuse.
    expect(PHONE_COMMANDS).not.toContain("deleteMeeting");
    expect(PHONE_COMMANDS).not.toContain("deleteFolderWithMeetings");
  });

  it("phone speakers: a meeting that did not finish recording stays editable, as on the desktop", async () => {
    // The list says Interrupted; the detail is the settled sample's, so only the state differs.
    const samples = sampleMeetings(SAMPLE_NOW);
    const meetings = samples.map((m, i) => (i === 1 ? { ...m, state: "Interrupted" as const } : m));
    const details = { [samples[1].id]: sampleDetail(samples[1]) };
    const { user } = renderPhone(createMockIpc({ now: SAMPLE_NOW, meetings, details }));
    await listLoaded();
    await user.click(within(main()).getAllByRole("button")[1]);
    await user.click(await screen.findByRole("tab", { name: "Speakers" }));
    const row = await screen.findByRole("listitem", { name: "Speaker 2" });
    expect(within(row).getByRole("button", { name: "Ignore" })).toBeEnabled();
    expect(screen.queryByText(SPEAKERS_LOCKED_NOTE)).toBeNull();
  });

  it("phone speakers: a read that fails after a change says so instead of leaving old cards silently", async () => {
    const base = createMockIpc({ now: SAMPLE_NOW });
    const refused = { kind: "internal", message: "Earshot could not read its meetings. Try again.", retryable: false };
    const getMeeting = base.getMeeting.bind(base);
    let reads = 0;
    vi.spyOn(base, "getMeeting").mockImplementation((m) => {
      reads += 1;
      return reads === 1 ? getMeeting(m) : Promise.reject(new IpcFailure(refused));
    });
    const { user } = renderPhone(base);
    await listLoaded();
    await user.click(within(main()).getAllByRole("button")[1]);
    await user.click(await screen.findByRole("tab", { name: "Speakers" }));
    const row = await screen.findByRole("listitem", { name: "Speaker 2" });
    await user.click(within(row).getByRole("button", { name: "Ignore" }));
    expect(await screen.findByText(refused.message)).toBeInTheDocument();
  });

  it("phone speakers: a persons list that cannot be read says so", async () => {
    const base = createMockIpc({ now: SAMPLE_NOW });
    const refused = { kind: "internal", message: "Earshot could not read its meetings. Try again.", retryable: false };
    vi.spyOn(base, "listPersons").mockRejectedValue(new IpcFailure(refused));
    const { user } = renderPhone(base);
    await listLoaded();
    await user.click(within(main()).getAllByRole("button")[1]);
    await user.click(await screen.findByRole("tab", { name: "Speakers" }));
    expect(await screen.findByText(refused.message)).toBeInTheDocument();
  });

  // ---- Export (T10.5c) ----

  /** Opens the second sample meeting (it has a summary) and waits for its Export button. */
  async function openForExport(user: ReturnType<typeof userEvent.setup>) {
    await listLoaded();
    const m = sampleMeetings(SAMPLE_NOW)[1];
    await user.click(within(main()).getByRole("button", { name: new RegExp(`^${m.title}`) }));
    return { id: m.id, button: await screen.findByRole("button", { name: PHONE_EXPORT }) };
  }

  /** `base` with every meeting reading as exported from this phone before. */
  function exportedBefore(base: Ipc): Ipc {
    return { ...base, getMeeting: async (meeting) => ({ ...(await base.getMeeting(meeting)), exported: true }) };
  }

  it("phone export: with no folder chosen the note goes to the share sheet and nothing is said", async () => {
    const { calls, user } = renderPhone();
    const { button } = await openForExport(user);
    await user.click(button);
    await waitFor(() => expect(calls.filter((c) => c === "exportPhoneMeeting")).toHaveLength(1));
    expect(screen.queryByText(/^Exported to /)).toBeNull();
    expect(screen.queryByRole("alertdialog")).toBeNull();
  });

  it("phone export: with a folder it says where the note went, then asks before exporting again", async () => {
    const { calls, user } = renderPhone(undefined, undefined, {
      vault: createMockPhoneVault({ chosen: { name: "Notes", usable: true } }),
    });
    const { id, button } = await openForExport(user);
    await user.click(button);
    expect(await screen.findByText(exportedText(mockNotePath(id)))).toBeInTheDocument();
    const exports = () => calls.filter((c) => c === "exportPhoneMeeting").length;
    expect(exports()).toBe(1);
    // Again: the shared question first; Cancel exports nothing.
    await user.click(button);
    const ask = await screen.findByRole("alertdialog", { name: REEXPORT_COPY.single });
    await user.click(within(ask).getByRole("button", { name: REEXPORT_COPY.cancel }));
    await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
    expect(exports()).toBe(1);
    await user.click(button);
    const again = await screen.findByRole("alertdialog", { name: REEXPORT_COPY.single });
    await user.click(within(again).getByRole("button", { name: REEXPORT_COPY.confirm }));
    await waitFor(() => expect(exports()).toBe(2));
  });

  it("phone export: a meeting exported before asks only when the note goes to a folder", async () => {
    // No folder: a share replaces no note, so no question.
    const shared = renderPhone(exportedBefore(createMockIpc({ now: SAMPLE_NOW })));
    const first = await openForExport(shared.user);
    await shared.user.click(first.button);
    await waitFor(() => expect(shared.calls).toContain("exportPhoneMeeting"));
    expect(screen.queryByRole("alertdialog")).toBeNull();
    cleanup();
    // A folder: the question before anything is exported.
    const toFolder = renderPhone(exportedBefore(createMockIpc({ now: SAMPLE_NOW })), undefined, {
      vault: createMockPhoneVault({ chosen: { name: "Notes", usable: true } }),
    });
    const second = await openForExport(toFolder.user);
    await toFolder.user.click(second.button);
    expect(await screen.findByRole("alertdialog", { name: REEXPORT_COPY.single })).toBeInTheDocument();
    expect(toFolder.calls).not.toContain("exportPhoneMeeting");
  });

  it("phone export: a folder read that fails asks before exporting a meeting exported before", async () => {
    const base = createMockPhoneVault();
    const { calls, user } = renderPhone(exportedBefore(createMockIpc({ now: SAMPLE_NOW })), undefined, {
      vault: { ...base, phoneVault: () => Promise.reject(new IpcFailure(BUSY)) },
    });
    const { button } = await openForExport(user);
    await user.click(button);
    expect(await screen.findByRole("alertdialog", { name: REEXPORT_COPY.single })).toBeInTheDocument();
    expect(calls).not.toContain("exportPhoneMeeting");
  });

  it("phone export: a refused export shows the phone's words", async () => {
    const refusal = { kind: "vault_unusable", message: "An invented refusal.", retryable: false };
    const { user } = renderPhone(undefined, undefined, {
      vault: createMockPhoneVault({ chosen: { name: "Notes", usable: false }, exportRefusal: refusal }),
    });
    const { button } = await openForExport(user);
    await user.click(button);
    expect(await screen.findByText(refusal.message)).toBeInTheDocument();
    expect(screen.queryByText(/^Exported to /)).toBeNull();
  });

  it("phone export: the Export button is a 48 px touch target", async () => {
    const { user } = renderPhone();
    const { button } = await openForExport(user);
    const style = getComputedStyle(button);
    expect(style.minHeight).toBe("48px");
    expect(style.minWidth).toBe("48px");
  });

  it("phone export: Back with the question open closes only the question and exports nothing", async () => {
    const pressed: (() => void)[] = [];
    const backButton: BackButton = (onBack) => {
      pressed.push(onBack);
      return () => {};
    };
    const { calls, user } = renderPhone(exportedBefore(createMockIpc({ now: SAMPLE_NOW })), undefined, {
      backButton,
      vault: createMockPhoneVault({ chosen: { name: "Notes", usable: true } }),
    });
    const { button } = await openForExport(user);
    await user.click(button);
    await screen.findByRole("alertdialog", { name: REEXPORT_COPY.single });
    // Past tabster's hide pass, as a person would be.
    await act(() => new Promise((r) => setTimeout(r, TABSTER_HIDE_PASS_MS)));
    act(() => pressed[pressed.length - 1]());
    await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
    expect(calls).not.toContain("exportPhoneMeeting");
    // Still on the meeting, and the page is reachable again.
    await act(() => new Promise((r) => setTimeout(r, TABSTER_HIDE_PASS_MS)));
    expect(screen.getByRole("button", { name: PHONE_EXPORT })).toBeInTheDocument();
    expect(main().closest("[aria-hidden='true']")).toBeNull();
    // A second Back closes the meeting.
    act(() => pressed[pressed.length - 1]());
    expect(await screen.findByRole("heading", { level: 1, name: "Meetings" })).toBeInTheDocument();
  });

  it("phone export: a double tap starts one run, and the button is off while it runs", async () => {
    let finish: (() => void) | undefined;
    const base = createMockPhoneVault({ chosen: { name: "Notes", usable: true } });
    const { calls, user } = renderPhone(undefined, undefined, {
      vault: {
        ...base,
        exportPhoneMeeting: (meeting) =>
          new Promise((resolve) => {
            finish = () => resolve({ note_path: mockNotePath(meeting) });
          }),
      },
    });
    const { button } = await openForExport(user);
    await user.dblClick(button);
    await waitFor(() => expect(button).toHaveAttribute("aria-disabled", "true"));
    expect(calls.filter((c) => c === "exportPhoneMeeting")).toHaveLength(1);
    act(() => finish?.());
    await waitFor(() => expect(button).not.toHaveAttribute("aria-disabled", "true"));
  });

  it("phone export: a double tap while the folder is read asks once", async () => {
    let answer: (() => void) | undefined;
    const base = createMockPhoneVault({ chosen: { name: "Notes", usable: true } });
    const { calls, user } = renderPhone(exportedBefore(createMockIpc({ now: SAMPLE_NOW })), undefined, {
      vault: {
        ...base,
        phoneVault: () =>
          new Promise((resolve) => {
            answer = () => resolve({ name: "Notes", usable: true });
          }),
      },
    });
    const { button } = await openForExport(user);
    await user.dblClick(button);
    expect(calls.filter((c) => c === "phoneVault")).toHaveLength(1);
    act(() => answer?.());
    expect(await screen.findAllByRole("alertdialog", { name: REEXPORT_COPY.single })).toHaveLength(1);
    expect(calls).not.toContain("exportPhoneMeeting");
  });

  it("phone export: the question's buttons are 48 px touch targets on the phone", async () => {
    const { user } = renderPhone(exportedBefore(createMockIpc({ now: SAMPLE_NOW })), undefined, {
      vault: createMockPhoneVault({ chosen: { name: "Notes", usable: true } }),
    });
    const { button } = await openForExport(user);
    await user.click(button);
    const ask = await screen.findByRole("alertdialog", { name: REEXPORT_COPY.single });
    const buttons = within(ask).getAllByRole("button");
    expect(buttons.map((b) => b.textContent)).toEqual([REEXPORT_COPY.confirm, REEXPORT_COPY.cancel]);
    for (const b of buttons) {
      const style = getComputedStyle(b);
      expect(style.minHeight).toBe("48px");
      expect(style.minWidth).toBe("48px");
    }
  });

  it("phone export: the touch rule for the question lives in the phone's shell, not the shared dialog", () => {
    expect(reexportQuestionSource).not.toMatch(/48px|minHeight/);
  });

  // ---- the recovery notice (T10.4n) ----

  /** A recording start-up recovery saved: the second sample meeting, 2 min 5 s of it. */
  const recoveredOf = () => ({ meeting: sampleMeetings(SAMPLE_NOW)[1].id, saved_ms: 125_000 });

  it("phone recovery: the list says once, in the desktop's words, that a recording was saved", async () => {
    const recovery = createMockPhoneRecovery({ recovered: [recoveredOf()] });
    const { user, calls } = renderPhone(undefined, undefined, { recovery });
    await listLoaded();
    // The desktop's notice, word for word.
    expect(await within(main()).findByText("Recording recovered")).toBeInTheDocument();
    expect(within(main()).getByText("Earshot closed during this recording. 2 minutes were saved.")).toBeInTheDocument();
    // Drawn: reported once, so Rust lets it go.
    await waitFor(() => expect(calls.filter((c) => c === "phoneRecoveredSeen")).toHaveLength(1));
    expect(await recovery.phoneRecoveredRecordings()).toEqual([]);
    // Open meeting opens it and closes the notice.
    await user.click(within(main()).getByRole("button", { name: "Open meeting" }));
    await screen.findByRole("heading", { name: "TL;DR" });
    await user.click(screen.getByRole("button", { name: "Back to meetings" }));
    await listLoaded();
    expect(within(main()).queryByText("Recording recovered")).toBeNull();
    expect(calls.filter((c) => c === "phoneRecoveredSeen")).toHaveLength(1);
    expect(calls.filter((c) => c === "phoneRecoveredRecordings")).toHaveLength(1);
  });

  it("phone recovery: Dismiss closes the notice, and a later start shows it no more", async () => {
    const recovery = createMockPhoneRecovery({ recovered: [recoveredOf()] });
    const { user } = renderPhone(undefined, undefined, { recovery });
    await listLoaded();
    await within(main()).findByText("Recording recovered");
    await user.click(within(main()).getByRole("button", { name: "Dismiss" }));
    expect(within(main()).queryByText("Recording recovered")).toBeNull();
    cleanup();
    // The app opened again over the same phone.
    renderPhone(undefined, undefined, { recovery });
    await listLoaded();
    expect(within(main()).queryByText("Recording recovered")).toBeNull();
  });

  it("phone recovery: a notice the list never drew is not reported, and shows at the next start", async () => {
    // The read answers only once the user has left the list.
    let answer: (r: { meeting: string; saved_ms: number }[]) => void = () => {};
    const held = createMockPhoneRecovery({ recovered: [recoveredOf()] });
    const slow: PhoneRecoveryIpc = {
      phoneRecoveredRecordings: () => new Promise((resolve) => (answer = resolve)),
      phoneRecoveredSeen: (m) => held.phoneRecoveredSeen(m),
    };
    const { user, calls } = renderPhone(undefined, undefined, { recovery: slow });
    await listLoaded();
    await user.click(within(nav()).getByRole("button", { name: "Settings" }));
    await act(async () => answer(await held.phoneRecoveredRecordings()));
    expect(calls).not.toContain("phoneRecoveredSeen");
    // Back on the list it is drawn, and only then reported.
    await user.click(within(nav()).getByRole("button", { name: "Meetings" }));
    expect(await within(main()).findByText("Recording recovered")).toBeInTheDocument();
    await waitFor(() => expect(calls).toContain("phoneRecoveredSeen"));
    expect(await held.phoneRecoveredRecordings()).toEqual([]);

    // A start whose report was refused (the app closed first, say) shows it again next time.
    cleanup();
    const kept = createMockPhoneRecovery({ recovered: [recoveredOf()] });
    const refusing: PhoneRecoveryIpc = {
      phoneRecoveredRecordings: () => kept.phoneRecoveredRecordings(),
      phoneRecoveredSeen: () => Promise.reject(new IpcFailure(BUSY)),
    };
    renderPhone(undefined, undefined, { recovery: refusing });
    await within(main()).findByText("Recording recovered");
    cleanup();
    renderPhone(undefined, undefined, { recovery: kept });
    expect(await within(main()).findByText("Recording recovered")).toBeInTheDocument();
  });

  it("phone recovery: a failed read shows nothing and nothing else breaks", async () => {
    const recovery: PhoneRecoveryIpc = {
      phoneRecoveredRecordings: () => Promise.reject(new IpcFailure(BUSY)),
      phoneRecoveredSeen: () => Promise.resolve(),
    };
    renderPhone(undefined, undefined, { recovery });
    await listLoaded();
    // Positive control: the list itself is drawn.
    expect(within(main()).getAllByRole("button").length).toBeGreaterThan(0);
    expect(within(main()).queryByText("Recording recovered")).toBeNull();
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("phone recovery: a notice drawn while the app is in the background is reported once it shows", async () => {
    const recovery = createMockPhoneRecovery({ recovered: [recoveredOf()] });
    // The page is hidden (the app in the background) when the list draws the notice.
    setWindowWatched(false, false);
    const { calls } = renderPhone(undefined, undefined, { recovery });
    await listLoaded();
    await within(main()).findByText("Recording recovered");
    // A visibilitychange that leaves it hidden reports nothing.
    await act(async () => document.dispatchEvent(new Event("visibilitychange")));
    expect(calls).not.toContain("phoneRecoveredSeen");
    expect(await recovery.phoneRecoveredRecordings()).toHaveLength(1);
    // Shown: reported, once.
    await act(async () => setWindowWatched(true, true, true));
    await waitFor(() => expect(calls.filter((c) => c === "phoneRecoveredSeen")).toHaveLength(1));
    await act(async () => setWindowWatched(true, true, true));
    expect(calls.filter((c) => c === "phoneRecoveredSeen")).toHaveLength(1);
    expect(await recovery.phoneRecoveredRecordings()).toEqual([]);
  });

  it("phone recovery: a notice that goes before the page shows is never reported", async () => {
    const recovery = createMockPhoneRecovery({ recovered: [recoveredOf()] });
    setWindowWatched(false, false);
    const { user, calls } = renderPhone(undefined, undefined, { recovery });
    await listLoaded();
    await within(main()).findByText("Recording recovered");
    // The list leaves the screen while hidden; showing the page later reports nothing.
    await user.click(within(nav()).getByRole("button", { name: "Settings" }));
    await act(async () => setWindowWatched(true, true, true));
    expect(calls).not.toContain("phoneRecoveredSeen");
    expect(await recovery.phoneRecoveredRecordings()).toHaveLength(1);
  });

  it("phone recovery: a failed read is read again when the list next loads, and reported once", async () => {
    const held = createMockPhoneRecovery({ recovered: [recoveredOf()] });
    let refuse = true;
    const recovery: PhoneRecoveryIpc = {
      phoneRecoveredRecordings: () =>
        refuse ? Promise.reject(new IpcFailure(BUSY)) : held.phoneRecoveredRecordings(),
      phoneRecoveredSeen: (m) => held.phoneRecoveredSeen(m),
    };
    // The list's first read fails too (the store still opening past its wait).
    const base = createMockIpc({ now: SAMPLE_NOW });
    let listFails = true;
    const slowBase: Ipc = {
      ...base,
      listMeetings: () => {
        if (!listFails) return base.listMeetings();
        listFails = false;
        return Promise.reject(new IpcFailure(BUSY));
      },
    };
    const { user, calls } = renderPhone(slowBase, undefined, { recovery });
    await within(main()).findByText(BUSY.message);
    await waitFor(() => expect(calls.filter((c) => c === "phoneRecoveredRecordings")).toHaveLength(1));
    expect(within(main()).queryByText("Recording recovered")).toBeNull();
    refuse = false;
    // Try again loads the list, and the notices are read again.
    await user.click(within(main()).getByRole("button", { name: "Try again" }));
    await listLoaded();
    expect(await within(main()).findByText("Recording recovered")).toBeInTheDocument();
    await waitFor(() => expect(calls.filter((c) => c === "phoneRecoveredSeen")).toHaveLength(1));
    expect(calls.filter((c) => c === "phoneRecoveredRecordings")).toHaveLength(2);
    // A later load after a good read reads nothing more and reports nothing more.
    await user.click(within(nav()).getByRole("button", { name: "Settings" }));
    await user.click(within(nav()).getByRole("button", { name: "Meetings" }));
    await listLoaded();
    expect(calls.filter((c) => c === "phoneRecoveredRecordings")).toHaveLength(2);
    expect(calls.filter((c) => c === "phoneRecoveredSeen")).toHaveLength(1);
  });

  /** A recovery part whose reads are answered by the test, one at a time, in order. */
  function heldReads(held: PhoneRecoveryIpc) {
    const pending: { resolve(r: { meeting: string; saved_ms: number }[]): void; reject(e: unknown): void }[] = [];
    const recovery: PhoneRecoveryIpc = {
      phoneRecoveredRecordings: () => new Promise((resolve, reject) => pending.push({ resolve, reject })),
      phoneRecoveredSeen: (m) => held.phoneRecoveredSeen(m),
    };
    return { recovery, pending };
  }

  /** An app part whose first list read is answered by the test, inside `act`, so the list's
   * effect that tells the notices the list has loaded has run before a notices read fails.
   * Waiting only for the spinner to go raced that effect: a read failing before it counts as
   * failing before the list loaded, the list load then reads again, and that read gets the one
   * retry (T10.8m, T10.8n). */
  async function heldList() {
    const base = createMockIpc({ now: SAMPLE_NOW });
    const view = await base.listMeetings();
    let answerList = () => {};
    let holdList = true;
    const ipc: Ipc = {
      ...base,
      listMeetings: () => {
        if (!holdList) return base.listMeetings();
        holdList = false;
        return new Promise((resolve) => {
          answerList = () => resolve(view);
        });
      },
    };
    return { ipc, answerList: () => act(async () => answerList()) };
  }

  it("phone recovery: a read that fails after the list loaded is retried once at once", async () => {
    const held = createMockPhoneRecovery({ recovered: [recoveredOf()] });
    const { recovery, pending } = heldReads(held);
    const list = await heldList();
    const { calls } = renderPhone(list.ipc, undefined, { recovery });
    // The list loads first; the notices read is still out.
    expect(pending).toHaveLength(1);
    await list.answerList();
    await listLoaded();
    expect(pending).toHaveLength(1);
    // It fails: one retry follows at once, within one flush, with no further list load.
    await act(async () => pending[0].reject(new IpcFailure(BUSY)));
    await act(async () => {});
    expect(pending).toHaveLength(2);
    await act(async () => pending[1].resolve(await held.phoneRecoveredRecordings()));
    expect(await within(main()).findByText("Recording recovered")).toBeInTheDocument();
    await waitFor(() => expect(calls.filter((c) => c === "phoneRecoveredSeen")).toHaveLength(1));
    expect(pending).toHaveLength(2);
  });

  it("phone recovery: a retry that fails too waits for the next list load", async () => {
    const held = createMockPhoneRecovery({ recovered: [recoveredOf()] });
    const { recovery, pending } = heldReads(held);
    const list = await heldList();
    const { user } = renderPhone(list.ipc, undefined, { recovery });
    expect(pending).toHaveLength(1);
    await list.answerList();
    await listLoaded();
    expect(pending).toHaveLength(1);
    await act(async () => pending[0].reject(new IpcFailure(BUSY)));
    // The one retry is asked within one flush (the positive case for the check below).
    await act(async () => {});
    expect(pending).toHaveLength(2);
    await act(async () => pending[1].reject(new IpcFailure(BUSY)));
    // No loop: nothing more is asked until the list loads again.
    await act(async () => {});
    expect(pending).toHaveLength(2);
    await user.click(within(nav()).getByRole("button", { name: "Settings" }));
    await user.click(within(nav()).getByRole("button", { name: "Meetings" }));
    await listLoaded();
    await waitFor(() => expect(pending).toHaveLength(3));
    await act(async () => pending[2].resolve(await held.phoneRecoveredRecordings()));
    expect(await within(main()).findByText("Recording recovered")).toBeInTheDocument();
  });
});
