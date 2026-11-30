// The phone's Summaries mock (T10.9b) against the shared tables: its view has earshot-android's
// keys (`fixtures/ui/phone_summaries_view_cases.json`, read by the Rust suite too), and its pick
// follows the one online service's switch cases (`fixtures/ui/online_service_cases.json`, which
// the runtime runs) for every case the phone can hold: no agent CLI before or after, steps the
// phone shows (the local model is never one).
import { describe, expect, it } from "vitest";

import onlineCases from "../../../../fixtures/ui/online_service_cases.json";
import viewCases from "../../../../fixtures/ui/phone_summaries_view_cases.json";
import type { ProviderChoice, StepChoice } from "./bindings";
import { createMockPhoneSummaries, plainHttpToItself } from "./mockPhoneSummaries";
import { ORDER_COPY } from "./summaryOrder";
import type { PhoneServiceChoice } from "./phone";

const PHONE_SERVICES = ["AnthropicApi", "OwnServer"];

describe("phone summaries mock", () => {
  it("phone summaries mock: the view has earshot-android's keys", async () => {
    const view = await createMockPhoneSummaries().phoneSummaries(true);
    expect(Object.keys(view).sort()).toEqual([...viewCases.keys].sort());
    expect(Object.keys(view.endpoint).sort()).toEqual([...viewCases.endpoint_keys].sort());
  });

  it("phone summaries mock: a pick follows the shared switch cases the phone can hold", async () => {
    const cases = onlineCases.switch.filter(
      (c) =>
        PHONE_SERVICES.includes(c.service) &&
        !c.order.some((s) => s === "ClaudeCode" || s === "Codex") &&
        !c.after.order.some((s) => s === "ClaudeCode" || s === "Codex"),
    );
    expect(cases.length).toBeGreaterThanOrEqual(2);
    const shown = (order: string[]): StepChoice[] =>
      order.filter((s) => s === "Endpoint").map(() => ({ kind: "Endpoint" }) as StepChoice);
    for (const c of cases) {
      const mock = createMockPhoneSummaries({
        computers: [],
        steps: shown(c.order),
        provider: c.provider as ProviderChoice,
        endpoint: { url: c.url, model: c.model },
        pick: c.order.includes("Endpoint")
          ? c.provider === "Anthropic"
            ? "AnthropicApi"
            : "OwnServer"
          : null,
      });
      const after = await mock.pickPhoneService(c.service as PhoneServiceChoice);
      if (after === null) throw new Error("the mock answers the section");
      expect(
        {
          order: after.steps.map((s) => s.step),
          provider: after.endpoint.provider,
          url: after.endpoint.url,
          model: after.endpoint.model,
          pick: after.online.service,
        },
        c.name,
      ).toEqual({
        order: shown(c.after.order),
        provider: c.after.provider,
        url: c.after.url,
        model: c.after.model,
        pick: c.after.pick,
      });
    }
  });

  it("phone summaries mock: your own server over plain http to the phone itself is refused, as earshot-android does", async () => {
    const cases = viewCases.own_server_plain_http;
    for (const url of cases.refused) expect(plainHttpToItself(url), url).toBe(true);
    for (const url of cases.accepted) expect(plainHttpToItself(url), url).toBe(false);
    for (const url of cases.refused) {
      const mock = createMockPhoneSummaries({ pick: "OwnServer" });
      await expect(mock.setPhoneSummaryOrder([{ kind: "Endpoint" }], { url, model: "invented" })).rejects.toMatchObject({
        error: { message: ORDER_COPY.phone.loopback_http },
      });
    }
    for (const url of cases.accepted) {
      const mock = createMockPhoneSummaries({ pick: "OwnServer" });
      const after = await mock.setPhoneSummaryOrder([{ kind: "Endpoint" }], { url, model: "invented" });
      expect(after?.endpoint.url, url).toBe(url);
    }
    // The Anthropic API to the phone itself stays allowed.
    const anthropic = createMockPhoneSummaries({ pick: "AnthropicApi" });
    const ok = await anthropic.setPhoneSummaryOrder([{ kind: "Endpoint" }], { url: "http://127.0.0.1:8080", model: "invented" });
    expect(ok?.endpoint.url).toBe("http://127.0.0.1:8080");
  });

  it("phone summaries mock: only the opening lists, and a failed read answers null", async () => {
    const mock = createMockPhoneSummaries({ rereadFails: true });
    expect((await mock.phoneSummaries(true)).offered).toHaveLength(2);
    expect(await mock.setPhoneSummaryOrder([], null)).toBeNull();
    expect((await mock.phoneSummaries(false)).offered).toHaveLength(0);
    expect(mock.relayRequests()).toBe(1);
  });
});
