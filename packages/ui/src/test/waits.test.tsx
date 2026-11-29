// The test helpers' waits by rounds (T10.8n): how many rounds the pages take, pinned so that a page
// needing more rounds than it used to shows up here, not as a slower wait that still passes.

import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import { ITEM, setup } from "./meetingDetail";
import { untilShown } from "./app";

describe("waits by rounds", () => {
  it("shows the meeting page's heading within one round", async () => {
    const { rounds } = await setup();
    expect(rounds).toBeLessThanOrEqual(1);
    expect(screen.getByRole("heading", { level: 1, name: ITEM.title })).toBeInTheDocument();
  });

  it("fails with what is on the page when something never shows", async () => {
    render(<p>Nothing here</p>);
    const waited = untilShown(() => screen.getByRole("heading", { name: "Never" }));
    await expect(waited).rejects.toThrow("not shown within");
    await expect(waited).rejects.toHaveProperty("cause.message", expect.stringContaining('role "heading"'));
  });
});
