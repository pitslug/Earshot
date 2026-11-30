// The phone's summaries (T10.9b): the Summaries section on Settings (the user's computers and
// the one online service, ticked in order; the online setup with the API key), the waiting
// banner with Stop on a meeting's page, the run note, the line for a meeting with no writer
// chosen and the list's "Summarising on another computer...", over the phone's allow-list only.
import { act, cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it } from "vitest";

import { type Ipc, SAMPLE_NOW, createMockIpc, sampleMeetings } from "../ipc";
import { sampleDetail } from "../ipc/mockDetail";
import { createMockPhoneRecorder } from "../ipc/mockPhoneRecorder";
import { MOCK_COMPUTERS, type MockPhoneSummariesOptions, createMockPhoneSummaries } from "../ipc/mockPhoneSummaries";
import { createMockPhoneVault } from "../ipc/mockPhoneVault";
import { phoneIpc } from "../ipc/phone";
import { ORDER_COPY, fillCopy } from "../ipc/summaryOrder";
import { listLoaded as sharedListLoaded } from "../test/app";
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

const KEY = "sk-ant-an-invented-ui-key-SECRET93";
const WAITING = "Waiting for Invented desk to write the summary.";

const listLoaded = () => sharedListLoaded(() => document.body);
const nav = () => screen.getByRole("navigation", { name: "Sections" });
const main = () => screen.getByRole("main");

function renderPhone(base: Ipc = createMockIpc({ now: SAMPLE_NOW }), summaries: MockPhoneSummariesOptions = {}) {
  const timer = createManualTimer(SAMPLE_NOW);
  const { ipc, calls } = recordingIpc(
    phoneIpc(base, createMockPhoneVault(), createMockPhoneRecorder({ now: timer.now }), {
      summaries: createMockPhoneSummaries(summaries),
    }),
  );
  const user = userEvent.setup();
  render(<PhoneRoot ipc={ipc} timer={timer} />);
  return { calls, user };
}

async function openSummaries(user: ReturnType<typeof userEvent.setup>) {
  await listLoaded();
  await user.click(within(nav()).getByRole("button", { name: "Settings" }));
  const region = within(main()).getByRole("region", { name: "Summaries" });
  await within(region).findByRole("list", { name: ORDER_COPY.page.list });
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
    });
    // The desktop keeps its own word.
    expect(ORDER_COPY.words.not_installed).toBe("not installed");
  });

  it("phone summaries: ticks the user's computers in order, moves and unticks them", async () => {
    const { user, calls } = renderPhone();
    const region = await openSummaries(user);
    expect(within(region).getByText(INTRO)).toBeInTheDocument();
    expect(within(region).getByText(NOTHING)).toBeInTheDocument();
    await user.click(within(region).getByRole("checkbox", { name: `Use ${laptopName}` }));
    await user.click(await within(region).findByRole("checkbox", { name: `Use ${deskName}` }));
    await waitFor(() => expect(ticked(region)).toEqual([`Computer:${LAPTOP.id}`, `Computer:${DESK.id}`]));
    expect(within(region).queryByText(NOTHING)).toBeNull();
    // The desk up: first now.
    await user.click(within(region).getByRole("button", { name: `Move ${deskName} up` }));
    await waitFor(() => expect(ticked(region)).toEqual([`Computer:${DESK.id}`, `Computer:${LAPTOP.id}`]));
    // Every tick saves at once; nothing the phone does not register is asked.
    expect(calls.filter((c) => c === "setPhoneSummaryOrder")).toHaveLength(3);
    // Unticking both: nothing chosen again.
    await user.click(within(region).getByRole("checkbox", { name: `Use ${deskName}` }));
    await user.click(await within(region).findByRole("checkbox", { name: `Use ${laptopName}` }));
    await within(region).findByText(NOTHING);
    expect(ticked(region)).toEqual([]);
    expect(calls).not.toContain("summaryOrder");
    expect(calls).not.toContain("setSummaryOrder");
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
    expect(await within(region).findByText(fillCopy(ORDER_COPY.page.too_many, { n: "3" }))).toBeInTheDocument();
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

  it("phone summaries: your own server set up is ticked after the computers, named by its host", async () => {
    const { user, calls } = renderPhone(undefined, { steps: [{ kind: "Computer", device: DESK.id }] });
    const region = await openSummaries(user);
    await user.selectOptions(within(region).getByRole("combobox", { name: ORDER_COPY.page.service_label }), "OwnServer");
    await user.click(await within(region).findByRole("button", { name: "Set up your own server" }));
    const form = within(region).getByRole("group", { name: ORDER_COPY.steps.endpoint_unset });
    await user.type(within(form).getByRole("textbox", { name: "Address" }), "https://models.example.test/v1");
    await user.type(within(form).getByRole("textbox", { name: "Model" }), "invented-model");
    await user.click(within(form).getByRole("button", { name: "Use this endpoint" }));
    await waitFor(() => expect(ticked(region)).toEqual([`Computer:${DESK.id}`, "online"]));
    expect(within(region).getByText("Model server (models.example.test)")).toBeInTheDocument();
    expect(within(region).getByText("Goes to models.example.test")).toBeInTheDocument();
    expect(calls).toContain("pickPhoneService");
    // No remote warning in this computer's words on the phone.
    expect(within(region).queryByText(/Nothing else leaves this computer/)).toBeNull();
  });

  it("phone summaries: the API key is saved with the phone's hint, never shown, and removed", async () => {
    const { user, calls } = renderPhone(undefined, {
      steps: [{ kind: "Endpoint" }],
      pick: "AnthropicApi",
      endpoint: { url: "https://api.anthropic.com", model: "claude-invented" },
    });
    const region = await openSummaries(user);
    const field = await within(region).findByLabelText("API key");
    expect(within(region).getByText(KEY_HINT)).toBeInTheDocument();
    await user.type(field, KEY);
    await user.click(within(region).getByRole("button", { name: "Save key" }));
    expect(await within(region).findByText("Key saved")).toBeInTheDocument();
    // The key is in no field, text or attribute once saved.
    expect(document.body.innerHTML).not.toContain("SECRET93");
    expect(calls).toContain("setPhoneApiKey");
    await user.click(within(region).getByRole("button", { name: "Remove key" }));
    expect(await within(region).findByLabelText("API key")).toHaveValue("");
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
    expect(await within(region).findByText(UNREADABLE)).toBeInTheDocument();
  });

  it("phone summaries: a stored pick of Claude Code says it runs only on a computer", async () => {
    const { user } = renderPhone(undefined, { pick: "ClaudeCode" });
    const region = await openSummaries(user);
    expect(within(region).getByText(AGENT_CLI)).toBeInTheDocument();
    // Positive control: picking a service the phone runs takes it away.
    await user.selectOptions(within(region).getByRole("combobox", { name: ORDER_COPY.page.service_label }), "OwnServer");
    await waitFor(() => expect(within(region).queryByText(AGENT_CLI)).toBeNull());
  });

  it("phone summaries: the waiting banner names the computer, and Stop withdraws it", async () => {
    const meetings = sampleMeetings(SAMPLE_NOW);
    const item = meetings[1];
    const { user, calls } = renderPhone(createMockIpc({ now: SAMPLE_NOW, meetings, waitingFor: { [item.id]: WAITING } }));
    await listLoaded();
    // The list says it, as the desktop does.
    expect(within(main()).getByText(new RegExp(ORDER_COPY.list_elsewhere.replace(/\./g, "\\.")))).toBeInTheDocument();
    await user.click(within(main()).getByRole("button", { name: new RegExp(`^${item.title}`) }));
    const banner = (await screen.findByText(WAITING)).closest("[role=status]") as HTMLElement;
    expect(within(banner).getByText("Summary on another computer")).toBeInTheDocument();
    await user.click(within(banner).getByRole("button", { name: "Stop the summary on Invented desk" }));
    await waitFor(() => expect(screen.queryByText(WAITING)).toBeNull());
    expect(calls).toContain("stopWaitingSummary");
    // The run note says it was stopped.
    expect(
      await screen.findByText(fillCopy(ORDER_COPY.stopped_note, { device: "Invented desk" })),
    ).toBeInTheDocument();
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
        createMockIpc({ now: SAMPLE_NOW, meetings: meetings.map((m, i) => (i === 1 ? item : m)), details }),
        chosen ? { steps: [{ kind: "Computer", device: DESK.id }] } : {},
      );
      await listLoaded();
      await user.click(within(main()).getByRole("button", { name: new RegExp(`^${item.title}`) }));
      await screen.findByRole("tab", { name: "Summary" });
      // The order's read answered (one flush after it was asked).
      await waitFor(() => expect(calls).toContain("phoneSummaries"));
      await act(async () => {});
    };
    await open(false);
    expect(await screen.findByText(NO_WRITER)).toBeInTheDocument();
    cleanup();
    // Positive control: with a computer chosen, nothing is said.
    await open(true);
    expect(screen.queryByText(NO_WRITER)).toBeNull();
  });

  it("phone summaries: the run note shows on the phone, in its words", async () => {
    const meetings = sampleMeetings(SAMPLE_NOW);
    const item = meetings[1];
    const note = `No summary. ${ORDER_COPY.writers.claude_code}: ${NOT_ON_PHONE}.`;
    const details = { [item.id]: { ...sampleDetail(item), summary: null, summary_run: note, waiting_for: null } };
    const { user } = renderPhone(createMockIpc({ now: SAMPLE_NOW, meetings, details }));
    await listLoaded();
    await user.click(within(main()).getByRole("button", { name: new RegExp(`^${item.title}`) }));
    expect(await screen.findByText(note)).toBeInTheDocument();
    // A run note is the account: the no-writer line is not said beside it.
    expect(screen.queryByText(NO_WRITER)).toBeNull();
  });
});
