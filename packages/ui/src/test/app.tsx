// The app as the UI tests render it, and the way they reach a Settings page (T12.55): one copy
// of the render tree and the Settings navigation for every test file.

import { type RenderResult, act, render, screen, within } from "@testing-library/react";
import { expect } from "vitest";
import type userEvent from "@testing-library/user-event";

import { type Ipc, IpcProvider } from "../ipc";
import { AppShell, type AppShellProps } from "../shell/AppShell";
import { EarshotThemeProvider } from "../theme/EarshotThemeProvider";

/** Renders the whole app (`AppShell` under the theme and `ipc`), as the window does. */
export function renderApp(ipc: Ipc, props: AppShellProps = {}): RenderResult {
  return render(
    <EarshotThemeProvider>
      <IpcProvider ipc={ipc}>
        <AppShell {...props} />
      </IpcProvider>
    </EarshotThemeProvider>,
  );
}

/** How many rounds `untilShown` gives the page. The mocks answer in promises and the tests' clocks
 * are manual timers, so what a test waits for takes a fixed number of rounds, never a span of
 * time: the meeting page's heading takes one (pinned by `test/waits.test.tsx`) and the list load
 * at most one (measured over the whole suite). Ten leaves room for a page that adds a read or two
 * before it shows, and is low enough that a page needing many more rounds than it should fails
 * here rather than passing slowly. */
const ACT_ROUNDS = 10;

/** One round inside `act`: the promises already answered and one turn of the event loop (which
 * runs React's scheduled work, passive effects included) run inside it, and the renders and
 * effects they cause have run when it returns. */
export async function actRound(): Promise<void> {
  await act(() => new Promise<void>((resolve) => setTimeout(resolve, 0)));
}

/** Lets the page run a round at a time until `check` passes (it throws until then, as a `getBy`
 * query or an `expect` does) and resolves with the rounds it took; at the cap it throws `check`'s
 * own last error, so a page that never shows always fails and says what is there. A wait by
 * rounds, never by `findBy`/`waitFor`, whose wait ends after 1 s of wall-clock time and so gave
 * up on a loaded host before the page rendered (T10.8n). */
export async function untilShown(check: () => unknown): Promise<number> {
  for (let round = 0; ; round++) {
    try {
      check();
      return round;
    } catch (e) {
      if (round >= ACT_ROUNDS) {
        throw new Error(`not shown within ${ACT_ROUNDS} rounds inside act`, { cause: e });
      }
    }
    await actRound();
  }
}

/** Waits until the window's first meeting-list read has answered (T14.49: that read waits for the
 * sync subscription, so right after a render the list shows only the "Loading meetings" spinner),
 * and the effects of the render that showed it have run (T10.8n: waiting only for the spinner to
 * go raced the list's passive effects). `scope` is where the spinner is looked for: the desktop's
 * home screen by default, the whole page for the phone. Call it before reading home or list
 * content synchronously, and before asserting that something there is absent, which would
 * otherwise pass while still loading. */
export async function listLoaded(scope: () => HTMLElement = () => screen.getByRole("main")): Promise<void> {
  await untilShown(() =>
    expect(within(scope()).queryByRole("progressbar", { name: "Loading meetings" })).toBeNull(),
  );
  // The render that took the spinner away may have happened outside `act` (while a caller's own
  // `findBy` waited), leaving its effects scheduled: one more round runs them.
  await actRound();
}

/** Opens Settings from the app and picks `section` in its navigation; resolves with the
 * navigation. Waiting for the page itself is the caller's. */
export async function openSettings(
  user: ReturnType<typeof userEvent.setup>,
  section: string,
): Promise<HTMLElement> {
  await user.click(await screen.findByRole("button", { name: "Settings" }));
  const nav = await screen.findByRole("navigation", { name: "Settings sections" });
  await user.click(within(nav).getByRole("button", { name: section }));
  return nav;
}

/** The header button that folds a Summaries writer's setup section (T12.96). */
export function setupToggle(section: HTMLElement): HTMLElement {
  const toggle = section.querySelector<HTMLElement>(":scope > button[aria-expanded]");
  if (toggle === null) throw new Error("the section has no fold button");
  return toggle;
}

/** Finds the Summaries writer's setup section named `name` (T12.96) and opens it when it is
 * folded away; resolves with the section. The sections start closed, so a test that reads or
 * types in a writer's form opens it first, as a person would. */
export async function openSetup(user: ReturnType<typeof userEvent.setup>, name: string): Promise<HTMLElement> {
  const section = await screen.findByRole("group", { name });
  const toggle = setupToggle(section);
  if (toggle.getAttribute("aria-expanded") !== "true") await user.click(toggle);
  return section;
}
