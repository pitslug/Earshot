// The phone's summaries (T10.9b): the Summaries section on Settings (the user's computers and
// the one online service, ticked in order; the online setup with the API key and the disclosure),
// the waiting banner with Stop on a meeting's page, the run note, the line for a meeting with no
// writer chosen and the list's "Summarising on another computer...", over the phone's allow-list
// only. Waits are `untilShown` rounds inside `act`, never a time limit.
import { act, cleanup, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it } from "vitest";

import { type Ipc, SAMPLE_NOW, createMockIpc, sampleMeetings } from "../ipc";
import { sampleDetail } from "../ipc/mockDetail";
import { createMockPhoneRecorder } from "../ipc/mockPhoneRecorder";
import {
  MOCK_COMPUTERS,
  type MockPhoneSummaries,
  type MockPhoneSummariesOptions,
  createMockPhoneSummaries,
} from "../ipc/mockPhoneSummaries";
import { createMockPhoneVault } from "../ipc/mockPhoneVault";
import { phoneIpc } from "../ipc/phone";
import { ORDER_COPY, fillCopy } from "../ipc/summaryOrder";
import { listLoaded as sharedListLoaded, untilShown } from "../test/app";
import { recordingIpc } from "../test/recordingIpc";
import { createManualTimer } from "../time";
import { PhoneRoot, phoneLine } from "./PhoneShell";

afterEach(cleanup);

/** The owner's words, 2026-11-30, pinned verbatim. */
const INTRO = "This phone doesn't write summaries itself. Tick who writes them, in order: your computers or an online service.";
const NOTHING = "Nothing is chosen to write this phone's summaries.";
const NO_WRITER = "No summary: choose who writes summaries in Settings, Summaries.";
const KEY_HINT =
  "Kept in this phone's secure storage, never in Earshot's database. It is sent only to the Anthropic address above.";
const AGENT_CLI =
  "Claude Code and Codex run only on a computer. Choose the Anthropic API or your own server to write summaries on this phone.";
const NOT_ON_PHONE = "not on this phone";
const UNREADABLE = "This phone's secure storage could not be read. Try again.";
const STOPPED = "You stopped this summary and asked {device} to stop writing it.";
const SERVER_HINT =
  "The server's API address without /chat/completions, for example http://192.168.1.10:8080/v1 for a server on your local network. Plain http only to the local network.";
const REMOTE =
  "The meeting's transcript, title, speaker names and notes are sent to {host}. Nothing else leaves this phone.";

const LOOPBACK = "plain http is only allowed to the local network; use https";

const KEY = "sk-ant-an-invented-ui-key-SECRET93";
const WAITING = "Waiting for Invented desk to write the summary.";

const listLoaded = () => sharedListLoaded(() => document.body);
const nav = () => screen.getByRole("navigation", { name: "Sections" });
const main = () => screen.getByRole("main");

/** The phone's own base mock (its Sync words, its stopped note). */
function phoneBase(more: Parameters<typeof createMockIpc>[0] = {}): Ipc {
  return createMockIpc({ now: SAMPLE_NOW, sync: { phone: true }, ...more });
}

function renderPhone(base: Ipc = phoneBase(), summaries: MockPhoneSummariesOptions = {}) {
  const timer = createManualTimer(SAMPLE_NOW);
  const mock: MockPhoneSummaries = createMockPhoneSummaries(summaries);
  const { ipc, calls } = recordingIpc(
    phoneIpc(base, createMockPhoneVault(), createMockPhoneRecorder({ now: timer.now }), { summaries: mock }),
  );
  const user = userEvent.setup();
  render(<PhoneRoot ipc={ipc} timer={timer} />);
  return { calls, user, mock };
}

async function openSummaries(user: ReturnType<typeof userEvent.setup>) {
  await listLoaded();
  await user.click(within(nav()).getByRole("button", { name: "Settings" }));
  const region = within(main()).getByRole("region", { name: "Summaries" });
  await untilShown(() => within(region).getByRole("list", { name: ORDER_COPY.page.list }));
  return region;
}

/** The ranks of the ticked rows, by their `data-step`. */
function ticked(region: HTMLElement): string[] {
  return [...region.querySelectorAll<HTMLElement>("li[data-rank]")]
    .sort((a, b) => Number(a.dataset.rank) - Number(b.dataset.rank))
    .map((li) => li.dataset.step ?? "");
}

const [DESK, LAPTOP] = MOCK_COMPUTERS;
const deskName = `On ${DESK.name} (${DESK.writer})`;
const laptopName = `On ${LAPTOP.name} (${LAPTOP.writer})`;

/** Opens meeting `title` from the list and waits for its tabs. */
async function openMeeting(user: ReturnType<typeof userEvent.setup>, title: string) {
  await listLoaded();
  await user.click(within(main()).getByRole("button", { name: new RegExp(`^${title}`) }));
  await untilShown(() => screen.getByRole("tab", { name: "Summary" }));
}

describe("phone summaries", () => {
  it("phone summaries: the owner's words are the shared table's, verbatim", () => {
    expect(ORDER_COPY.phone).toEqual({
      intro: INTRO,
      nothing_chosen: NOTHING,
      no_writer: NO_WRITER,
      key_hint: KEY_HINT,
      agent_cli: AGENT_CLI,
      not_on_this_phone: NOT_ON_PHONE,
      key_unreadable: UNREADABLE,
      stopped_note: STOPPED,
      server_hint: SERVER_HINT,
      remote_warning: REMOTE,
      loopback_http: LOOPBACK,
    });
    // The desktop keeps its own words.
    expect(ORDER_COPY.words.not_installed).toBe("not installed");
    expect(ORDER_COPY.stopped_note).toContain("Re-summarise");
  });

  it("phone summaries: ticks the user's computers in order, moves and unticks them", async () => {
    const { user, calls } = renderPhone();
    const region = await openSummaries(user);
    expect(within(region).getByText(INTRO)).toBeInTheDocument();
    expect(within(region).getByText(NOTHING)).toBeInTheDocument();
    await user.click(within(region).getByRole("checkbox", { name: `Use ${laptopName}` }));
    await untilShown(() => expect(ticked(region)).toEqual([`Computer:${LAPTOP.id}`]));
    await user.click(within(region).getByRole("checkbox", { name: `Use ${deskName}` }));
    await untilShown(() => expect(ticked(region)).toEqual([`Computer:${LAPTOP.id}`, `Computer:${DESK.id}`]));
    expect(within(region).queryByText(NOTHING)).toBeNull();
    // The desk up: first now.
    await user.click(within(region).getByRole("button", { name: `Move ${deskName} up` }));
    await untilShown(() => expect(ticked(region)).toEqual([`Computer:${DESK.id}`, `Computer:${LAPTOP.id}`]));
    expect(calls.filter((c) => c === "setPhoneSummaryOrder")).toHaveLength(3);
    // Unticking both: nothing chosen again.
    await user.click(within(region).getByRole("checkbox", { name: `Use ${deskName}` }));
    await untilShown(() => expect(ticked(region)).toEqual([`Computer:${LAPTOP.id}`]));
    await user.click(within(region).getByRole("checkbox", { name: `Use ${laptopName}` }));
    await untilShown(() => within(region).getByText(NOTHING));
    expect(ticked(region)).toEqual([]);
    expect(calls).not.toContain("summaryOrder");
    expect(calls).not.toContain("setSummaryOrder");
  });

  it("phone summaries: only the opening asks the relay; a change keeps the computers it listed", async () => {
    const { user, mock } = renderPhone();
    const region = await openSummaries(user);
    expect(mock.relayRequests()).toBe(1);
    await user.click(within(region).getByRole("checkbox", { name: `Use ${deskName}` }));
    await untilShown(() => expect(ticked(region)).toEqual([`Computer:${DESK.id}`]));
    await user.selectOptions(within(region).getByRole("combobox", { name: ORDER_COPY.page.service_label }), "OwnServer");
    await untilShown(() => within(region).getByRole("button", { name: "Set up your own server" }));
    // Two changes, no request: the laptop the opening listed is still offered.
    expect(mock.relayRequests()).toBe(1);
    expect(within(region).getByRole("checkbox", { name: `Use ${laptopName}` })).not.toBeChecked();
  });

  it("phone summaries: a change stored whose read failed is read again and shown, never refused", async () => {
    const { user, calls } = renderPhone(undefined, { rereadFails: true });
    const region = await openSummaries(user);
    await user.click(within(region).getByRole("checkbox", { name: `Use ${deskName}` }));
    await untilShown(() => expect(ticked(region)).toEqual([`Computer:${DESK.id}`]));
    // Read again without asking the relay, and nothing said as a refusal.
    expect(calls.filter((c) => c === "phoneSummaries")).toHaveLength(2);
    expect(within(region).queryByRole("alert")).toBeNull();
    expect(within(region).getByRole("checkbox", { name: `Use ${laptopName}` })).toBeInTheDocument();
  });

  it("phone summaries: a fourth writer is refused with the desktop's words, nothing saved", async () => {
    const computers = [...MOCK_COMPUTERS, { id: "0190f1a2-0000-7000-8000-00000000c0de", name: "Rack", writer: "local model" }];
    const { user, calls } = renderPhone(undefined, {
      computers,
      steps: computers.map((c) => ({ kind: "Computer" as const, device: c.id })),
      pick: "OwnServer",
      endpoint: { url: "https://models.example.test/v1", model: "invented" },
    });
    const region = await openSummaries(user);
    const before = calls.length;
    await user.click(within(region).getByRole("checkbox", { name: "Use Model server (models.example.test)" }));
    await untilShown(() => within(region).getByText(fillCopy(ORDER_COPY.page.too_many, { n: "3" })));
    expect(calls.slice(before)).not.toContain("setPhoneSummaryOrder");
  });

  it("phone summaries: the online row offers only the Anthropic API and your own server", async () => {
    const { user } = renderPhone();
    const region = await openSummaries(user);
    const picker = within(region).getByRole("combobox", { name: ORDER_COPY.page.service_label });
    const options = within(picker)
      .getAllByRole("option")
      .map((o) => o.textContent);
    expect(options).toEqual([ORDER_COPY.page.choose_service, ORDER_COPY.steps.endpoint_anthropic, ORDER_COPY.steps.endpoint_unset]);
  });

  it("phone summaries: your own server set up is ticked after the computers, with the phone's hint and disclosure", async () => {
    const { user, calls } = renderPhone(undefined, { steps: [{ kind: "Computer", device: DESK.id }] });
    const region = await openSummaries(user);
    await user.selectOptions(within(region).getByRole("combobox", { name: ORDER_COPY.page.service_label }), "OwnServer");
    await untilShown(() => within(region).getByRole("button", { name: "Set up your own server" }));
    await user.click(within(region).getByRole("button", { name: "Set up your own server" }));
    const form = within(region).getByRole("group", { name: ORDER_COPY.steps.endpoint_unset });
    expect(within(form).getByText(SERVER_HINT)).toBeInTheDocument();
    await user.type(within(form).getByRole("textbox", { name: "Address" }), "https://models.example.test/v1");
    // The disclosure shows before the service can be ticked, in the phone's words.
    const disclosure = fillCopy(REMOTE, { host: "models.example.test" });
    expect(within(form).getByText(disclosure)).toBeInTheDocument();
    expect(within(region).queryByText(/Nothing else leaves this computer/)).toBeNull();
    await user.type(within(form).getByRole("textbox", { name: "Model" }), "invented-model");
    await user.click(within(form).getByRole("button", { name: "Use this endpoint" }));
    await untilShown(() => expect(ticked(region)).toEqual([`Computer:${DESK.id}`, "online"]));
    expect(within(region).getByText("Model server (models.example.test)")).toBeInTheDocument();
    expect(within(region).getByText("Goes to models.example.test")).toBeInTheDocument();
    // Stored and ticked: still disclosed.
    expect(within(region).getByText(disclosure)).toBeInTheDocument();
    expect(calls).toContain("pickPhoneService");
  });

  it("phone summaries: your own server over plain http to this phone is refused in the owner's words", async () => {
    const { user } = renderPhone(undefined, { pick: "OwnServer" });
    const region = await openSummaries(user);
    await user.click(within(region).getByRole("button", { name: "Set up your own server" }));
    const form = within(region).getByRole("group", { name: ORDER_COPY.steps.endpoint_unset });
    await user.type(within(form).getByRole("textbox", { name: "Address" }), "http://127.0.0.1:8080/v1");
    await user.type(within(form).getByRole("textbox", { name: "Model" }), "invented-model");
    await user.click(within(form).getByRole("button", { name: "Use this endpoint" }));
    await untilShown(() => within(region).getByText(LOOPBACK));
    expect(ticked(region)).toEqual([]);
  });

  it("phone summaries: a key stored whose section cannot be read is cleared from the field and the section says so", async () => {
    const { user, calls } = renderPhone(undefined, {
      steps: [{ kind: "Endpoint" }],
      pick: "AnthropicApi",
      endpoint: { url: "https://api.anthropic.com", model: "claude-invented" },
      rereadFails: true,
      quietReadFails: true,
    });
    const region = await openSummaries(user);
    await untilShown(() => within(region).getByLabelText("API key"));
    await user.type(within(region).getByLabelText("API key"), KEY);
    await user.click(within(region).getByRole("button", { name: "Save key" }));
    // Stored, then both reads failed: the typed key is gone, and the section says it could not
    // be read; no refusal is shown for something saved.
    await untilShown(() => within(region).getByText(ORDER_COPY.page.not_read));
    expect(within(region).getByLabelText("API key")).toHaveValue("");
    expect(document.body.innerHTML).not.toContain("SECRET93");
    expect(calls).toContain("setPhoneApiKey");
  });

  it("phone summaries: with a remote address stored, typing a local one still names the stored host", async () => {
    const { user } = renderPhone(undefined, {
      steps: [{ kind: "Endpoint" }],
      pick: "OwnServer",
      endpoint: { url: "https://llm.example.test/v1", model: "invented" },
    });
    const region = await openSummaries(user);
    await user.click(within(region).getByRole("button", { name: /^Your own server, / }));
    const stored = fillCopy(REMOTE, { host: "llm.example.test" });
    await untilShown(() => within(region).getByText(stored));
    const address = within(region).getByRole("textbox", { name: "Address" });
    await user.clear(address);
    await user.type(address, "http://192.168.1.10:8080/v1");
    // Meetings still go to the stored host until the new address is saved.
    expect(within(region).getByText(stored)).toBeInTheDocument();
  });

  it("phone summaries: a typed remote address over a different stored one is named before it is saved", async () => {
    const { user } = renderPhone(undefined, {
      steps: [{ kind: "Endpoint" }],
      pick: "OwnServer",
      endpoint: { url: "https://llm.example.test/v1", model: "invented" },
    });
    const region = await openSummaries(user);
    await user.click(within(region).getByRole("button", { name: /^Your own server, / }));
    await untilShown(() => within(region).getByText(fillCopy(REMOTE, { host: "llm.example.test" })));
    const address = within(region).getByRole("textbox", { name: "Address" });
    await user.clear(address);
    await user.type(address, "https://other-llm.example.org/v1");
    expect(within(region).getByText(fillCopy(REMOTE, { host: "other-llm.example.org" }))).toBeInTheDocument();
    expect(within(region).queryByText(fillCopy(REMOTE, { host: "llm.example.test" }))).toBeNull();
  });

  it("phone summaries: nothing stored and a typed remote address names it; both local say nothing", async () => {
    const { user } = renderPhone(undefined, { pick: "OwnServer" });
    const region = await openSummaries(user);
    await user.click(within(region).getByRole("button", { name: "Set up your own server" }));
    const address = within(region).getByRole("textbox", { name: "Address" });
    await user.type(address, "https://llm.example.test/v1");
    expect(within(region).getByText(fillCopy(REMOTE, { host: "llm.example.test" }))).toBeInTheDocument();
    await user.clear(address);
    await user.type(address, "http://10.0.0.5:8080/v1");
    expect(address).toHaveValue("http://10.0.0.5:8080/v1");
    expect(within(region).queryByText(/Nothing else leaves this phone/)).toBeNull();
  });

  it("phone summaries: an address on the local network needs no disclosure", async () => {
    const { user } = renderPhone(undefined, {
      pick: "OwnServer",
      endpoint: { url: "http://192.168.1.10:8080/v1", model: "invented" },
    });
    const region = await openSummaries(user);
    await user.click(within(region).getByRole("button", { name: /^Your own server, / }));
    // Positive control: the form is open, its hint shown.
    await untilShown(() => within(region).getByText(SERVER_HINT));
    expect(within(region).queryByText(/Nothing else leaves this phone/)).toBeNull();
  });

  it("phone summaries: the Anthropic API at an address of the user's own names that host", async () => {
    const { user } = renderPhone(undefined, {
      steps: [{ kind: "Endpoint" }],
      pick: "AnthropicApi",
      endpoint: { url: "https://claude-gateway.example.test", model: "claude-invented" },
    });
    const region = await openSummaries(user);
    // Ticked with no key: the setup is open by itself.
    await untilShown(() => within(region).getByText(fillCopy(REMOTE, { host: "claude-gateway.example.test" })));
    expect(within(region).queryByText(fillCopy(REMOTE, { host: "api.anthropic.com" }))).toBeNull();
  });

  it("phone summaries: the API key is saved with the phone's hint, never shown, and removed", async () => {
    const { user, calls } = renderPhone(undefined, {
      steps: [{ kind: "Endpoint" }],
      pick: "AnthropicApi",
      endpoint: { url: "https://api.anthropic.com", model: "claude-invented" },
    });
    const region = await openSummaries(user);
    await untilShown(() => within(region).getByLabelText("API key"));
    expect(within(region).getByText(KEY_HINT)).toBeInTheDocument();
    await user.type(within(region).getByLabelText("API key"), KEY);
    await user.click(within(region).getByRole("button", { name: "Save key" }));
    await untilShown(() => within(region).getByText("Key saved"));
    // The key is in no field, text or attribute once saved.
    expect(document.body.innerHTML).not.toContain("SECRET93");
    expect(calls).toContain("setPhoneApiKey");
    await user.click(within(region).getByRole("button", { name: "Remove key" }));
    await untilShown(() => expect(within(region).getByLabelText("API key")).toHaveValue(""));
    expect(calls).toContain("removePhoneApiKey");
  });

  it("phone summaries: secure storage that cannot be read is said in the phone's words", async () => {
    const { user } = renderPhone(undefined, {
      steps: [{ kind: "Endpoint" }],
      pick: "AnthropicApi",
      endpoint: { url: "https://api.anthropic.com", model: "claude-invented" },
      keystoreFails: true,
    });
    const region = await openSummaries(user);
    await untilShown(() => within(region).getByText(UNREADABLE));
  });

  it("phone summaries: a stored pick of Claude Code says it runs only on a computer", async () => {
    const { user } = renderPhone(undefined, { pick: "ClaudeCode" });
    const region = await openSummaries(user);
    expect(within(region).getByText(AGENT_CLI)).toBeInTheDocument();
    // Positive control: picking a service the phone runs takes it away.
    await user.selectOptions(within(region).getByRole("combobox", { name: ORDER_COPY.page.service_label }), "OwnServer");
    await untilShown(() => expect(within(region).queryByText(AGENT_CLI)).toBeNull());
  });

  it("phone summaries: the waiting banner names the computer, and Stop withdraws it in the phone's words", async () => {
    const meetings = sampleMeetings(SAMPLE_NOW);
    const item = meetings[1];
    const { user, calls } = renderPhone(phoneBase({ meetings, waitingFor: { [item.id]: WAITING } }));
    await listLoaded();
    // The list says it, as the desktop does.
    expect(within(main()).getByText(new RegExp(ORDER_COPY.list_elsewhere.replace(/\./g, "\\.")))).toBeInTheDocument();
    await openMeeting(user, item.title);
    await untilShown(() => screen.getByText(WAITING));
    const banner = screen.getByText(WAITING).closest("[role=status]") as HTMLElement;
    expect(within(banner).getByText("Summary on another computer")).toBeInTheDocument();
    await user.click(within(banner).getByRole("button", { name: "Stop the summary on Invented desk" }));
    await untilShown(() => expect(screen.queryByText(WAITING)).toBeNull());
    expect(calls).toContain("stopWaitingSummary");
    // The run note says it was stopped, with no Re-summarise.
    await untilShown(() => screen.getByText(fillCopy(STOPPED, { device: "Invented desk" })));
  });

  it("phone summaries: the list line says a summary is written elsewhere only when it is", () => {
    const [m] = sampleMeetings(SAMPLE_NOW);
    const ready = { ...m, state: "Ready" as const, duration_ms: 60_000, new_summary: false };
    expect(phoneLine({ ...ready, summary_elsewhere: true })).toContain(ORDER_COPY.list_elsewhere);
    expect(phoneLine({ ...ready, summary_elsewhere: false })).not.toContain(ORDER_COPY.list_elsewhere);
  });

  it("phone summaries: a meeting with no summary says where to choose a writer while none is chosen", async () => {
    const meetings = sampleMeetings(SAMPLE_NOW);
    const item = { ...meetings[1], state: "Ready" as const };
    const details = {
      [item.id]: { ...sampleDetail(item), summary: null, summary_run: null, waiting_for: null, recorded_elsewhere: false },
    };
    const open = async (chosen: boolean) => {
      const { user, calls } = renderPhone(
        phoneBase({ meetings: meetings.map((m, i) => (i === 1 ? item : m)), details }),
        chosen ? { steps: [{ kind: "Computer", device: DESK.id }] } : {},
      );
      await openMeeting(user, item.title);
      // The order's read answered (one round after it was asked).
      await untilShown(() => expect(calls).toContain("phoneSummaries"));
      await act(async () => {});
    };
    await open(false);
    await untilShown(() => screen.getByText(NO_WRITER));
    cleanup();
    // Positive control: with a computer chosen, nothing is said.
    await open(true);
    expect(screen.queryByText(NO_WRITER)).toBeNull();
  });

  it("phone summaries: a one-step run that ended unanswered says no summary, in the existing copy", async () => {
    // T10.9c ruling: the same string the Rust suite pins
    // (`summaries_run_note_of_one_computer_step_on_the_phone_says_no_summary`).
    const note = fillCopy(ORDER_COPY.no_summary, {
      steps: fillCopy(ORDER_COPY.step_outcome, { writer: "Invented desk", word: ORDER_COPY.words.no_reply }),
    });
    expect(note).toBe("No summary. Invented desk: no reply.");
    const meetings = sampleMeetings(SAMPLE_NOW);
    const item = meetings[1];
    const details = { [item.id]: { ...sampleDetail(item), summary: null, summary_run: note, waiting_for: null } };
    const { user } = renderPhone(phoneBase({ meetings, details }));
    await openMeeting(user, item.title);
    await untilShown(() => screen.getByText(note));
  });

  it("phone summaries: the run note shows on the phone, in its words", async () => {
    const meetings = sampleMeetings(SAMPLE_NOW);
    const item = meetings[1];
    const note = `No summary. ${ORDER_COPY.writers.claude_code}: ${NOT_ON_PHONE}.`;
    const details = { [item.id]: { ...sampleDetail(item), summary: null, summary_run: note, waiting_for: null } };
    const { user } = renderPhone(phoneBase({ meetings, details }));
    await openMeeting(user, item.title);
    await untilShown(() => screen.getByText(note));
    // A run note is the account: the no-writer line is not said beside it.
    expect(screen.queryByText(NO_WRITER)).toBeNull();
  });
});
