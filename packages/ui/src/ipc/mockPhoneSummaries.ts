// The phone's Summaries section for the browser preview and the tests (T10.9b). It follows
// earshot-android's `phone_summary_page` in outline: the computers are given and listed only on
// the section's opening (`phoneSummaries(true)`, counted as relay requests), a change answers the
// section read without listing (or `null` when told its read fails), labels come from
// `ORDER_COPY` as the desktop's do, a pick follows the one online service's rules (a provider
// change clears the address and model and drops the endpoint's step; pinned against
// `fixtures/ui/online_service_cases.json`), and the key is kept as a flag, never the key.

import type { ProviderChoice, StepChoice, StepView } from "./bindings";
import { IpcFailure } from "./ipc";
import { isLocalHost } from "./localHost";
import type { PhoneServiceChoice, PhoneSummariesIpc, PhoneSummariesView } from "./phone";
import { ORDER_COPY, fillCopy, sameStep } from "./summaryOrder";

/** One of the user's computers that offers summaries. */
export type MockComputer = { id: string; name: string; writer: string };

export type MockPhoneSummariesOptions = {
  /** The computers the vault lists as offering summaries. */
  computers?: MockComputer[];
  /** The order at the start (the steps the phone runs: computers and the endpoint). */
  steps?: StepChoice[];
  /** The service picked at the start: one the phone runs, or an agent CLI (none on the row). */
  pick?: PhoneServiceChoice | "ClaudeCode" | null;
  /** The endpoint's provider at the start (default: the pick's, else OpenAI-compatible). */
  provider?: ProviderChoice;
  /** The endpoint at the start. */
  endpoint?: { url: string; model: string };
  /** A key is saved at the start. */
  keySaved?: boolean;
  /** Android Keystore cannot be read. */
  keystoreFails?: boolean;
  /** Every change is stored, then its read fails: it answers `null`. */
  rereadFails?: boolean;
  /** Every read without listing fails too (the section's fallback read after a change). */
  quietReadFails?: boolean;
};

/** The mock with how many times the relay was asked for the computers. */
export type MockPhoneSummaries = PhoneSummariesIpc & { relayRequests(): number };

/** Two invented computers the preview offers unless told otherwise. */
export const MOCK_COMPUTERS: MockComputer[] = [
  { id: "0190f1a2-0000-7000-8000-00000000d35c", name: "Desk", writer: "local model" },
  { id: "0190f1a2-0000-7000-8000-00000000a1e7", name: "Laptop", writer: "local model" },
];

const ANTHROPIC_URL = "https://api.anthropic.com";

function host(url: string): string | null {
  try {
    const h = new URL(url).hostname.replace(/^\[|\]$/g, "");
    return h === "" ? null : h;
  } catch {
    return null;
  }
}

/** Whether `url` is plain http to the phone itself (`localhost`, IPv4 127/8, IPv6 `::1` and
 * its IPv4-mapped forms): earshot-android's `plain_http_to_itself`, pinned by
 * `fixtures/ui/phone_summaries_view_cases.json` in both suites. */
export function plainHttpToItself(url: string): boolean {
  let parsed: URL;
  try {
    parsed = new URL(url.trim());
  } catch {
    return false;
  }
  if (parsed.protocol !== "http:") return false;
  const h = parsed.hostname.replace(/^\[|\]$/g, "").toLowerCase();
  if (h === "localhost") return true;
  if (/^127\.\d+\.\d+\.\d+$/.test(h)) return true;
  // WHATWG URLs print IPv6 compressed and IPv4-mapped forms in hex (::ffff:7f00:1).
  return h === "::1" || /^::ffff:7f[0-9a-f]{2}:[0-9a-f]{1,4}$/.test(h);
}

/** The endpoint provider a phone service uses. */
export function providerOf(service: PhoneServiceChoice): ProviderChoice {
  return service === "AnthropicApi" ? "Anthropic" : "OpenAiCompatible";
}

/** The Summaries section kept in memory. */
export function createMockPhoneSummaries(options: MockPhoneSummariesOptions = {}): MockPhoneSummaries {
  const computers = options.computers ?? MOCK_COMPUTERS;
  let steps: StepChoice[] = [...(options.steps ?? [])];
  let pick = options.pick ?? null;
  let provider: ProviderChoice =
    options.provider ?? (pick === "AnthropicApi" || pick === "OwnServer" ? providerOf(pick) : "OpenAiCompatible");
  let endpoint = { ...(options.endpoint ?? { url: "", model: "" }) };
  let keySaved = options.keySaved ?? false;
  const failing = options.keystoreFails ?? false;
  let requests = 0;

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
    if (provider === "Anthropic") {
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

  const view = (list: boolean): PhoneSummariesView => {
    if (list) requests += 1;
    const phonePick = pick === "AnthropicApi" || pick === "OwnServer" ? pick : null;
    const setUp = endpoint.url !== "" && endpoint.model !== "";
    const picked = phonePick === null ? null : viewOf({ kind: "Endpoint" });
    const listed: StepChoice[] = list ? computers.map((c) => ({ kind: "Computer", device: c.id })) : [];
    const offered = [...listed, ...steps.filter((s) => s.kind === "Computer" && !listed.some((l) => sameStep(l, s)))];
    const h = host(endpoint.url);
    return {
      steps: steps.map(viewOf),
      offered: offered.map(viewOf),
      online: {
        service: phonePick,
        step: phonePick !== null && setUp ? { kind: "Endpoint" } : null,
        reason: phonePick === null ? ORDER_COPY.page.choose_service : setUp ? null : ORDER_COPY.page.not_set_up,
        label: picked?.label ?? null,
        destination: picked?.destination ?? null,
      },
      notes: [],
      max_steps: 3,
      devices_problem: null,
      endpoint: { provider, ...endpoint },
      anthropic_url: ANTHROPIC_URL,
      endpoint_host: h,
      endpoint_local: h !== null && isLocalHost(h),
      key_saved: !failing && keySaved && provider === "Anthropic",
      key_problem: failing ? ORDER_COPY.phone.key_unreadable : null,
      agent_cli_note: pick === "ClaudeCode" ? ORDER_COPY.phone.agent_cli : null,
    };
  };
  const changed = (): PhoneSummariesView | null => (options.rereadFails ? null : view(false));

  const refuse = (message: string, kind = "invalid_setting"): never => {
    throw new IpcFailure({ kind, message, retryable: false });
  };

  return {
    relayRequests: () => requests,
    phoneSummaries: async (list) => {
      if (!list && options.quietReadFails) {
        throw new IpcFailure({ kind: "internal", message: "Earshot could not read its meetings. Try again.", retryable: false });
      }
      return view(list);
    },
    setPhoneSummaryOrder: async (next, given) => {
      if (next.some((s) => s.kind === "ClaudeCode" || s.kind === "Codex")) refuse(ORDER_COPY.phone.agent_cli);
      if (next.length > 3) refuse(ORDER_COPY.refusals.too_many_steps);
      if (next.some((s, i) => next.findIndex((t) => sameStep(s, t)) !== i)) refuse(ORDER_COPY.refusals.twice);
      const fields = given ?? endpoint;
      if (next.some((s) => s.kind === "Endpoint") && (fields.url.trim() === "" || fields.model.trim() === "")) {
        refuse(ORDER_COPY.page.not_set_up);
      }
      if (given !== null && provider === "OpenAiCompatible" && plainHttpToItself(given.url)) {
        refuse(ORDER_COPY.phone.loopback_http);
      }
      steps = [...next];
      if (given !== null) endpoint = { url: given.url.trim(), model: given.model.trim() };
      return changed();
    },
    // The one online service's switch (docs/summary-order.md 12.7a): a provider change clears
    // the address and model and drops the endpoint's step; the same provider keeps both.
    pickPhoneService: async (service) => {
      if (providerOf(service) !== provider) {
        provider = providerOf(service);
        endpoint = { url: "", model: "" };
        steps = steps.filter((s) => s.kind !== "Endpoint");
      }
      pick = service;
      return changed();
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
      return changed();
    },
    removePhoneApiKey: async () => {
      if (failing) refuse(ORDER_COPY.phone.key_unreadable, "api_key");
      keySaved = false;
      return changed();
    },
  };
}
