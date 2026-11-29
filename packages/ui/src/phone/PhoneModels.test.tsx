// The phone's models section on Settings (T10.4g): what the phone needs, with sizes, downloads,
// progress, Stop, removal and refusals in the phone's words, over the phone's allow-list only.
import { act, cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it } from "vitest";

import { IpcFailure, SAMPLE_NOW, createMockIpc } from "../ipc";
import { type PhoneModelItem, type PhoneModelsIpc, phoneIpc } from "../ipc/phone";
import { createMockPhoneVault } from "../ipc/mockPhoneVault";
import { createMockPhoneRecorder } from "../ipc/mockPhoneRecorder";
import { MOCK_DOWNLOAD_BYTES_PER_MS, createMockPhoneModels, mockToDownload } from "../ipc/mockPhoneModels";
import { recordingIpc } from "../test/recordingIpc";
import { type ManualTimer, createManualTimer } from "../time";
import { PhoneRoot } from "./PhoneShell";
import {
  MODELS_POLL_MS,
  PHONE_MODELS_INTRO,
  PHONE_MODEL_CONTINUE,
  PHONE_MODELS_ALL_DOWNLOADED,
  PHONE_MODELS_FINISHING,
  downloadLabel,
  modelStateLine,
  toDownloadLine,
} from "./models";

afterEach(cleanup);

function renderModels(models: PhoneModelsIpc, timer: ManualTimer = createManualTimer(SAMPLE_NOW)) {
  const { ipc, calls } = recordingIpc(
    phoneIpc(createMockIpc({ now: SAMPLE_NOW }), createMockPhoneVault(), createMockPhoneRecorder({ now: timer.now }), {
      models,
    }),
  );
  const user = userEvent.setup();
  render(<PhoneRoot ipc={ipc} timer={timer} />);
  return { calls, user, timer };
}

async function openModels(user: ReturnType<typeof userEvent.setup>) {
  await waitFor(() => expect(screen.queryByRole("progressbar", { name: "Loading meetings" })).toBeNull());
  await user.click(within(screen.getByRole("navigation", { name: "Sections" })).getByRole("button", { name: "Settings" }));
  const region = screen.getByRole("region", { name: "Models" });
  await within(region).findByText("Speech helpers");
  return region;
}

const item = (over: Partial<PhoneModelItem>): PhoneModelItem => ({
  name: "parakeet-tdt-110m",
  title: "Parakeet 110M",
  size: 478_000_000,
  installed: "no",
  held: 0,
  removable: false,
  downloading: false,
  problem: null,
  ...over,
});

describe("phone models", () => {
  it("phone models: each model's line says its size and state, never 100% before the end", () => {
    expect(modelStateLine(item({}))).toBe("Not downloaded (478 MB)");
    expect(modelStateLine(item({ installed: "yes", held: 478_000_000 }))).toBe("Downloaded (478 MB)");
    expect(modelStateLine(item({ installed: "partly", held: 119_500_000 }))).toBe("Partly downloaded: 25% of 478 MB");
    expect(modelStateLine(item({ downloading: true, installed: "partly", held: 477_999_999 }))).toBe(
      "Downloading: 99% of 478 MB",
    );
    expect(modelStateLine(item({ size: 2_510_000_000, downloading: true }))).toBe("Downloading: 0% of 2.5 GB");
    expect(downloadLabel(item({ installed: "partly", held: 1 }))).toBe(PHONE_MODEL_CONTINUE);
    expect(downloadLabel(item({}))).toBe("Download");
  });

  it("phone models: the total still to download is shown before anything starts, and nothing starts by itself", async () => {
    const { user, calls } = renderModels(createMockPhoneModels({ held: { "parakeet-tdt-110m": 78_000_000 } }));
    const region = await openModels(user);
    // 38.9 MB + 2.51 GB + (478 - 78) MB + 148 MB.
    expect(within(region).getByText("Still to download: 3.1 GB")).toBeInTheDocument();
    expect(calls.filter((c) => c !== "phoneModels" && /PhoneModel/.test(c))).toEqual([]);
    expect(within(region).queryByRole("progressbar")).toBeNull();
    const view = (models: PhoneModelItem[]) => ({ models, to_download: mockToDownload(models) });
    expect(toDownloadLine(view([item({ installed: "yes", held: 478_000_000 })]))).toBe(PHONE_MODELS_ALL_DOWNLOADED);
    expect(toDownloadLine(view([item({ size: 147_964_211 })]))).toBe("Still to download: 148 MB");
    // Every byte held but not yet unpacked (an archive fetched, its extraction still to end):
    // never "every model is downloaded".
    const unpacking = view([
      item({ installed: "yes", held: 478_000_000 }),
      item({ name: "speech-helpers", installed: "partly", size: 38_882_946, held: 38_882_946 }),
    ]);
    expect(unpacking.to_download).toBe(0);
    expect(toDownloadLine(unpacking)).toBe(PHONE_MODELS_FINISHING);
    expect(toDownloadLine({ ...unpacking, models: [{ ...unpacking.models[1], downloading: true }] })).toBe(
      PHONE_MODELS_FINISHING,
    );
  });

  it("phone models: Settings lists what the phone needs with sizes and offers Download", async () => {
    const { user } = renderModels(createMockPhoneModels({ held: { "speech-helpers": 38_882_946 } }));
    const region = await openModels(user);
    expect(within(region).getByText(PHONE_MODELS_INTRO)).toBeInTheDocument();
    const rows = within(within(region).getByRole("list")).getAllByRole("listitem");
    expect(rows.map((r) => r.querySelector(".fui-Body1")?.textContent)).toEqual([
      "Speech helpers",
      "Parakeet 0.6B v2",
      "Parakeet 110M",
      "Whisper base.en",
    ]);
    expect(within(rows[0]).getByText("Downloaded (39 MB)")).toBeInTheDocument();
    // Downloaded and always kept: nothing to press.
    expect(within(rows[0]).queryAllByRole("button")).toHaveLength(0);
    expect(within(rows[1]).getByText("Not downloaded (2.5 GB)")).toBeInTheDocument();
    expect(within(rows[1]).getAllByRole("button").map((b) => b.getAttribute("aria-label"))).toEqual([
      "Download Parakeet 0.6B v2",
    ]);
    // A model's name is never its manifest id.
    expect(region.textContent).not.toContain("parakeet-tdt");
  });

  it("phone models: a download shows its progress while it runs, polled until it ends", async () => {
    const timer = createManualTimer(SAMPLE_NOW);
    const { user, calls } = renderModels(createMockPhoneModels({ now: timer.now }), timer);
    const region = await openModels(user);
    await user.click(within(region).getByRole("button", { name: "Download Whisper base.en" }));
    const bar = await within(region).findByRole("progressbar", { name: "Downloading Whisper base.en" });
    expect(within(region).getByText("Downloading: 0% of 148 MB")).toBeInTheDocument();
    const polls = () => calls.filter((c) => c === "phoneModels").length;
    const before = polls();
    act(() => timer.advance(MODELS_POLL_MS * 2));
    await within(region).findByText(`Downloading: ${Math.floor(((MODELS_POLL_MS * 2 * MOCK_DOWNLOAD_BYTES_PER_MS) / 147_964_211) * 100)}% of 148 MB`);
    expect(polls()).toBe(before + 2);
    expect(bar).toBeInTheDocument();
    // It ends: the line says so and polling stops.
    act(() => timer.advance(10_000));
    await within(region).findByText("Downloaded (148 MB)");
    expect(within(region).queryByRole("progressbar", { name: "Downloading Whisper base.en" })).toBeNull();
    const ended = polls();
    act(() => timer.advance(MODELS_POLL_MS * 5));
    expect(polls()).toBe(ended);
  });

  it("phone models: Stop keeps what arrived, offers Continue download and Remove, and Remove frees it", async () => {
    const timer = createManualTimer(SAMPLE_NOW);
    const { user } = renderModels(createMockPhoneModels({ now: timer.now }), timer);
    const region = await openModels(user);
    await user.click(within(region).getByRole("button", { name: "Download Parakeet 110M" }));
    act(() => timer.advance(MODELS_POLL_MS));
    await user.click(await within(region).findByRole("button", { name: "Stop Parakeet 110M" }));
    await within(region).findByText("Partly downloaded: 4% of 478 MB");
    expect(within(region).getByRole("button", { name: `${PHONE_MODEL_CONTINUE} Parakeet 110M` })).toBeInTheDocument();
    await user.click(within(region).getByRole("button", { name: "Remove Parakeet 110M" }));
    await within(region).findByText("Not downloaded (478 MB)");
    expect(within(region).queryByRole("button", { name: "Remove Parakeet 110M" })).toBeNull();
  });

  it("phone models: a failed download shows the phone's words on its row", async () => {
    const copy = "The download stopped because of a network problem. Try again: it carries on from where it stopped.";
    const { user } = renderModels(createMockPhoneModels({ fail: { "base.en": copy } }));
    const region = await openModels(user);
    await user.click(within(region).getByRole("button", { name: "Download Whisper base.en" }));
    const rows = within(within(region).getByRole("list")).getAllByRole("listitem");
    expect(await within(rows[3]).findByText(copy)).toBeInTheDocument();
    expect(within(rows[2]).queryByText(copy)).toBeNull();
  });

  it("phone models: a refused command shows its words and the list stays", async () => {
    const refusal = { kind: "busy", message: "An invented refusal.", retryable: true };
    const base = createMockPhoneModels();
    const { user } = renderModels({ ...base, downloadPhoneModel: () => Promise.reject(new IpcFailure(refusal)) });
    const region = await openModels(user);
    await user.click(within(region).getByRole("button", { name: "Download Parakeet 110M" }));
    expect(await within(region).findByText(refusal.message)).toBeInTheDocument();
    expect(within(region).getByText("Parakeet 110M")).toBeInTheDocument();
  });

  it("phone models: a list that cannot be read says so", async () => {
    const refusal = { kind: "not_on_phone", message: "Models are downloaded only on the phone.", retryable: false };
    const { user } = renderModels(createMockPhoneModels({ refuse: refusal }));
    await waitFor(() => expect(screen.queryByRole("progressbar", { name: "Loading meetings" })).toBeNull());
    await user.click(within(screen.getByRole("navigation", { name: "Sections" })).getByRole("button", { name: "Settings" }));
    const region = screen.getByRole("region", { name: "Models" });
    expect(await within(region).findByText(refusal.message)).toBeInTheDocument();
    expect(within(region).queryByRole("list")).toBeNull();
  });

  it("phone models: the buttons are 48 px touch targets", async () => {
    const { user } = renderModels(createMockPhoneModels({ held: { "parakeet-tdt-110m": 1_000 } }));
    const region = await openModels(user);
    const buttons = within(region).getAllByRole("button");
    expect(buttons.length).toBeGreaterThan(2);
    for (const button of buttons) {
      const style = getComputedStyle(button);
      expect(style.minHeight).toBe("48px");
      expect(style.minWidth).toBe("48px");
    }
  });
});
