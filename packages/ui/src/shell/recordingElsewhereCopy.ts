// A meeting another device is still recording (T10.8h): its rows synced in, its length not yet,
// so it reads `RecordingElsewhere` (never Interrupted) until its length arrives through sync.
// The one TypeScript copy, read from `fixtures/ui/recording_elsewhere_copy_cases.json`, whose
// cases earshot-views' tests build through the real list and detail builders.

import table from "../../../../fixtures/ui/recording_elsewhere_copy_cases.json";

/** The copy: `list` ends the list row's second line and is the meeting page's header word;
 * `page` is the summary tab's text while the meeting has no summary. */
export const RECORDING_ELSEWHERE_COPY: Readonly<typeof table.copy> = table.copy;
