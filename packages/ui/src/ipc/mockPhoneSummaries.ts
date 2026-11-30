// The phone's Summaries section for the browser preview and the tests (T10.9b). It follows
// earshot-android's `phone_summary_page` in outline only: the computers are given, labels come
// from `ORDER_COPY` as the desktop's do, a pick of another service clears the address and model,
// and the key is kept as a flag (never the key itself).

import type { StepChoice, StepView } from "./bindings";
import { IpcFailure } from "./ipc";
import type { PhoneServiceChoice, PhoneSummariesIpc, PhoneSummariesView } from "./phone";
import { ORDER_COPY, fillCopy, sameStep } from "./summaryOrder";

/** One of the user's computers that offers summaries. */
export type MockComputer = { id: string; name: string; writer: string };

export type MockPhoneSummariesOptions = {
  /** The computers the vault lists as offering summaries. */
  computers?: MockComputer[];
  /** The order at the start. */
  steps?: StepChoice[];
  /** The service picked at the start: one the phone runs, or an agent CLI (none on the row). */
  pick?: PhoneServiceChoice | "ClaudeCode" | null;
  /** The endpoint at the start. */
  endpoint?: { url: string; model: string };
  /** A key is saved at the start. */
  keySaved?: boolean;
  /** Android Keystore cannot be read. */
  keystoreFails?: boolean;
};

/** Two invented computers the preview offers unless told otherwise. */
export const MOCK_COMPUTERS: MockComputer[] = [
  { id: "0190f1a2-0000-7000-8000-00000000d35c", name: "Desk", writer: "local model" },
  { id: "0190f1a2-0000-7000-8000-00000000a1e7", name: "Laptop", writer: "local model" },
];

const ANTHROPIC_URL = "https://api.anthropic.com";

function host(url: string): string | null {
  try {
    return new URL(url).host || null;
  } catch {
    return null;
  }
}

/** The Summaries section kept in memory. */
export function createMockPhoneSummaries(options: MockPhoneSummariesOptions = {}): PhoneSummariesIpc {
  const computers = options.computers ?? MOCK_COMPUTERS;
  let steps: StepChoice[] = [...(options.steps ?? [])];
  let pick = options.pick ?? null;
  let endpoint = { ...(options.endpoint ?? { url: "", model: "" }) };
  let keySaved = options.keySaved ?? false;
  const failing = options.keystoreFails ?? false;

  const viewOf = (step: StepChoice): StepView => {
    if (step.kind === "Computer") {
      const c = computers.find((x) => x.id === step.device);
      const device = c?.name ?? ORDER_COPY.unnamed;
      return c === undefined
        ? {
            step,
            label: fillCopy(ORDER_COPY.steps.computer_no_writer, { device }),
            destination: fillCopy(ORDER_COPY.destinations.computer_no_writer, { device }),
          }
        : {
            step,
            label: fillCopy(ORDER_COPY.steps.computer, { device, writer: c.writer }),
            destination: fillCopy(ORDER_COPY.destinations.computer, { device, writer: c.writer }),
          };
    }
    const h = host(endpoint.url);
    if (pick === "AnthropicApi" || (h !== null && endpoint.url.startsWith(ANTHROPIC_URL))) {
      return { step, label: ORDER_COPY.steps.endpoint_anthropic, destination: ORDER_COPY.destinations.endpoint_anthropic };
    }
    return h === null || endpoint.model === ""
      ? { step, label: ORDER_COPY.steps.endpoint_unset, destination: ORDER_COPY.destinations.endpoint_unset }
      : {
          step,
          label: fillCopy(ORDER_COPY.steps.endpoint_server, { host: h }),
          destination: fillCopy(ORDER_COPY.destinations.endpoint_server, { host: h }),
        };
  };

  const view = (): PhoneSummariesView => {
    const phonePick = pick === "AnthropicApi" || pick === "OwnServer" ? pick : null;
    const setUp = endpoint.url !== "" && endpoint.model !== "";
    const picked = phonePick === null ? null : viewOf({ kind: "Endpoint" });
    const offered = [
      ...computers.map((c): StepChoice => ({ kind: "Computer", device: c.id })),
      ...steps.filter((s) => s.kind === "Computer" && !computers.some((c) => c.id === s.device)),
    ];
    return {
      steps: steps.map(viewOf),
      offered: offered.map(viewOf),
      online: {
        service: phonePick,
        step: phonePick !== null && setUp ? { kind: "Endpoint" } : null,
        reason:
          phonePick === null ? ORDER_COPY.page.choose_service : setUp ? null : ORDER_COPY.page.not_set_up,
        label: picked?.label ?? null,
        destination: picked?.destination ?? null,
      },
      notes: [],
      max_steps: 3,
      devices_problem: null,
      endpoint: { provider: phonePick === "AnthropicApi" ? "Anthropic" : "OpenAiCompatible", ...endpoint },
      anthropic_url: ANTHROPIC_URL,
      key_saved: !failing && keySaved && phonePick === "AnthropicApi",
      key_problem: failing ? ORDER_COPY.phone.key_unreadable : null,
      agent_cli_note: pick === "ClaudeCode" ? ORDER_COPY.phone.agent_cli : null,
    };
  };

  const refuse = (message: string, kind = "invalid_setting"): never => {
    throw new IpcFailure({ kind, message, retryable: false });
  };

  return {
    // The computers are always listed: the mock asks no relay.
    phoneSummaries: async () => view(),
    setPhoneSummaryOrder: async (next, given) => {
      if (next.some((s) => s.kind === "ClaudeCode" || s.kind === "Codex")) refuse(ORDER_COPY.phone.agent_cli);
      if (next.length > 3) refuse(ORDER_COPY.refusals.too_many_steps);
      if (next.some((s, i) => next.findIndex((t) => sameStep(s, t)) !== i)) refuse(ORDER_COPY.refusals.twice);
      const fields = given ?? endpoint;
      if (next.some((s) => s.kind === "Endpoint") && (fields.url.trim() === "" || fields.model.trim() === "")) {
        refuse(ORDER_COPY.page.not_set_up);
      }
      steps = [...next];
      if (given !== null) endpoint = { url: given.url.trim(), model: given.model.trim() };
      return view();
    },
    pickPhoneService: async (service) => {
      if (service !== pick) {
        endpoint = { url: "", model: "" };
        steps = steps.filter((s) => s.kind !== "Endpoint");
      }
      pick = service;
      return view();
    },
    setPhoneApiKey: async (key) => {
      if (failing) refuse(ORDER_COPY.phone.key_unreadable, "api_key");
      // The desktop mock's words for the same refusals.
      const k = key.trim();
      if (k === "") refuse("This API key cannot be saved: it is empty.");
      if (/[\s\u0000-\u001f\u007f]/.test(k)) {
        refuse("This API key cannot be saved: it holds spaces or line breaks; paste only the key.");
      }
      keySaved = true;
      return view();
    },
    removePhoneApiKey: async () => {
      if (failing) refuse(ORDER_COPY.phone.key_unreadable, "api_key");
      keySaved = false;
      return view();
    },
  };
}
