// A meeting another device recorded that has not finished there yet (T10.8h): that device may
// still be recording it or may have stopped without saving. Its rows synced in, its length not
// yet, so it reads `UnfinishedElsewhere` (never Interrupted) until its length arrives through
// sync. The one TypeScript copy, read from `fixtures/ui/unfinished_elsewhere_copy_cases.json`,
// whose cases earshot-views' tests build through the real list and detail builders.

import table from "../../../../fixtures/ui/unfinished_elsewhere_copy_cases.json";

/** The copy: `list` ends the list row's second line and is the meeting page's header word;
 * `page` is the summary tab's text while the meeting has no summary, and the reason shown on
 * the edits it locks. */
export const UNFINISHED_ELSEWHERE_COPY: Readonly<typeof table.copy> = table.copy;
