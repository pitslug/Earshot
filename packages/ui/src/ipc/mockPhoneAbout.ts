// The phone's third-party notices for the browser preview and the tests (T10.6d). The real text
// is assembled by `cargo xtask android build` and read from the APK; this stands in for it.

import { IpcFailure, type IpcError } from "./ipc";
import type { PhoneAboutIpc } from "./phone";

/** The preview's stand-in for the notices (invented: the real file is only in a built APK). */
export const MOCK_NOTICES = `# Third-party notices: Earshot for Android (arm64-v8a)

Earshot is under the MIT licence, text 1 below. It is built with the software listed here.

## Rust crates compiled into libearshot_android_lib.so

example-crate 1.0.0 | MIT OR Apache-2.0 | https://crates.io/crates/example-crate/1.0.0
    Licence texts: 2

## Licence texts

### Text 1

MIT License

### Text 2

Invented licence text for the preview.
`;

export type MockPhoneAboutOptions = {
  /** The notices' text (default `MOCK_NOTICES`). */
  notices?: string;
  /** A refusal every read answers with instead. */
  fails?: IpcError;
};

/** The notices from memory. */
export function createMockPhoneAbout(options: MockPhoneAboutOptions = {}): PhoneAboutIpc {
  return {
    thirdPartyNotices: async () => {
      if (options.fails !== undefined) throw new IpcFailure(options.fails);
      return options.notices ?? MOCK_NOTICES;
    },
  };
}
