// A meeting another device recorded (T10.8f): its recording and the voices its final pass
// stored stay on that device (audio never syncs). The one TypeScript copy, read from
// `fixtures/ui/recorded_elsewhere_copy_cases.json`, whose cases earshot-views' tests build
// through the real detail builder and Save.

import table from "../../../../fixtures/ui/recorded_elsewhere_copy_cases.json";

/** The copy (`{name}` filled with a function replacer: a name can hold `$&`). */
export const RECORDED_ELSEWHERE_COPY: Readonly<typeof table.copy> = table.copy;
