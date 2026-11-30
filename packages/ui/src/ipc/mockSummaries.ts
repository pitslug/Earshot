// The Summaries page part of the mock `Ipc` (T7.4g): the settings with the Rust rules
// (`earshot_runtime::summary_settings`) and their messages, and an API key kept in memory
// that, as in the app, is never returned. The same on both sample machines (the model in use
// comes from the Models mock) except Claude Code's status (T7.4ga): signed in on the desktop,
// installed but not signed in on the Surface; and Codex's (T7.4gc): installed and signed in
// with ChatGPT on the desktop, not installed on the Surface. The rules, messages and limits
// copied from Rust are pinned by `fixtures/ui/summary_settings_cases.json`, which this mock's
// tests and the app's own run (T12.20): a Rust change that alters one fails both until the table
// and this copy follow. Fixed messages, limits and templates are read from that table itself.

import table from "../../../../fixtures/ui/summary_settings_cases.json";
import { withoutEndQuotes } from "../detail/dictionaryWord";
import { DAMAGED_COPY, DAMAGED_KIND } from "./damagedCopy";
import {
  type ClaudeCodeStatusView,
  type CodexStatusView,
  IpcFailure,
  KEY_UNREADABLE_KIND,
  type PersonItem,
  type SummarySettingsValue,
  type SummarySettingsView,
} from "./ipc";
import { isLocalHost } from "./localHost";
import type { SampleMachine } from "./mockModels";
import { peopleLeftOut } from "./mockWords";
import type { SummaryStyleView, SummaryTemplateOption } from "./summaryStyle";
import type { SummaryVocabularyAdded, SummaryVocabularyView } from "./summaryVocabulary";

/** The Anthropic API address the app offers. */
export const MOCK_ANTHROPIC_URL = table.messages.anthropic_url;

/** The reason the app gives when summarising during the meeting cannot be used. */
export const LIVE_NEEDS_LOCAL = table.messages.live_needs_local;

/** What the app says when a token of the transcript holds no word (T12.15f). */
export const NOT_A_WORD = table.messages.not_a_word;

/** What the Summaries mock starts with. */
export interface SummariesMockData {
  /** The stored settings (default: on this computer, no endpoint, live off). */
  settings?: Partial<SummarySettingsValue>;
  /** Whether an API key is stored at the start (saved for the starting settings' address). */
  apiKeySaved?: boolean;
  /** The key stored at the start was saved before T14.31, with no recorded address: it counts
   * for the Anthropic API address only. */
  apiKeyFromBefore?: boolean;
  /** Every key call fails as Credential Manager failing with this HRESULT (`keyStoreFailed`). */
  keyStoreError?: number;
  /** A key is stored that cannot be read (damaged, or saved by a newer Earshot; T10.10c): asking
   * whether one is saved fails until it is removed, and removing it works. */
  keyUnreadable?: boolean;
  /** What `claudeCodeStatus` answers (default: the sample machine's, `CLAUDE_CODE_STATUS`). */
  claudeCode?: ClaudeCodeStatusView;
  /** What `codexStatus` answers (default: the sample machine's, `CODEX_STATUS`). */
  codex?: CodexStatusView;
  /** The stored summary style (T7.4b; default: none). */
  style?: string;
  /** The chosen summary template (T12.17; default: "standard"). */
  template?: string;
  /** The stored Dictionary words (T12.15a; default: none). */
  vocabulary?: string[];
  /** Stored Dictionary words not in use because the list joined by Dictionary sync passes a
   * limit (T11.3e; default 0). The mock runs no sync: this is fixture data. */
  notInUse?: number;
}

/** What the desktop says when the stored key cannot be read (`credentials.rs`, through
 * `summaries::key_error`). */
export const KEY_UNREADABLE_MESSAGE =
  "Windows Credential Manager failed: the saved key cannot be read; remove it and save it again.";

/** What the desktop says when a Credential Manager call fails with the HRESULT `code`
 * (`credentials::store_failed`, the owner's copy word for word; `0x` and eight hex digits). */
export function keyStoreFailed(code: number): string {
  const hex = `0x${(code >>> 0).toString(16).padStart(8, "0")}`;
  return `Windows Credential Manager failed (error ${hex}). Try again.`;
}

/** What the Dictionary page says about `n` words not in use (the app's copy,
 * `summary_vocabulary::not_in_use_note`, T11.3e); `null` for none. */
export function notInUseNote(n: number): string | null {
  if (n <= 0) return null;
  if (n === 1) return table.messages.not_in_use.one;
  return table.messages.not_in_use.many.replace("{n}", String(n));
}

/** What the Dictionary page says about `n` saved names never given to a summary (the app's copy, `summary_vocabulary::people_left_out_note`, T12.91a); `null` for none. */
export function peopleLeftOutNote(n: number): string | null {
  if (n <= 0) return null;
  if (n === 1) return table.messages.people_left_out.one;
  return table.messages.people_left_out.many.replace("{n}", String(n));
}

/** The longest summary style the app accepts (`earshot_core::prompt::MAX_STYLE_CHARS`). */
export const MAX_STYLE_CHARS = table.limits.max_style_chars;

/** The summary templates the app offers, in its order, with its words (the app's copy,
 * `earshot_core::prompt::StylePreset` and `summary_style::template_options`, T12.17). */
export const SUMMARY_TEMPLATES: SummaryTemplateOption[] = table.templates.options;

/** What the app says about a template it does not offer. */
export const UNKNOWN_TEMPLATE = table.templates.unknown_error;

/** The most Dictionary words the app accepts (`earshot_core::prompt::MAX_VOCABULARY_WORDS`). */
export const MAX_VOCABULARY_WORDS = table.limits.max_vocabulary_words;
/** The longest Dictionary word (`earshot_core::prompt::MAX_VOCABULARY_WORD_CHARS`). */
export const MAX_VOCABULARY_WORD_CHARS = table.limits.max_vocabulary_word_chars;
/** The longest Dictionary in all (`earshot_core::prompt::MAX_VOCABULARY_CHARS`). */
export const MAX_VOCABULARY_CHARS = table.limits.max_vocabulary_chars;

/** What the page says when the installed Claude Code has no `--effort` (the app's copy,
 * `summaries::EFFORT_NEEDS_NEWER`, T12.18). */
export const CLAUDE_CODE_EFFORT_NEEDS_NEWER = table.messages.effort_needs_newer;

/** Claude Code's status on each sample machine (the app's copy, `summaries::claude_code_status`). */
export const CLAUDE_CODE_STATUS: Record<SampleMachine, ClaudeCodeStatusView> = {
  desktop: {
    state: "SignedIn",
    version: "2.1.290 (Claude Code)",
    message: "Claude Code 2.1.290 is installed and signed in.",
    fix: null,
    effort_note: null,
  },
  surface: {
    state: "NotSignedIn",
    version: "2.1.290 (Claude Code)",
    message: "Claude Code 2.1.290 is installed but not signed in.",
    fix: "Open Claude Code and sign in (in a terminal, run claude, then /login), then check again.",
    effort_note: null,
  },
};

/** Claude Code's status when it is not installed. */
export const CLAUDE_CODE_NOT_INSTALLED: ClaudeCodeStatusView = {
  state: "NotInstalled",
  version: null,
  message: table.messages.claude_code_not_installed.message,
  fix: table.messages.claude_code_not_installed.fix,
  effort_note: null,
};

/** Codex's status when it is not installed (the app's copy, `summaries::codex_status`). */
export const CODEX_NOT_INSTALLED: CodexStatusView = {
  state: "NotInstalled",
  version: null,
  message: table.messages.codex_not_installed.message,
  fix: table.messages.codex_not_installed.fix,
};

/** Codex's status on each sample machine. */
export const CODEX_STATUS: Record<SampleMachine, CodexStatusView> = {
  desktop: {
    state: "SignedIn",
    version: "codex-cli 0.155.1",
    message: "Codex 0.155.1 is installed and signed in with ChatGPT.",
    fix: null,
  },
  surface: CODEX_NOT_INSTALLED,
};

/** The Summaries page methods of the mock. */
export interface SummariesMock {
  summarySettings(): Promise<SummarySettingsView>;
  setSummarySettings(settings: SummarySettingsValue): Promise<SummarySettingsView>;
  setApiKey(key: string): Promise<void>;
  hasApiKey(): Promise<boolean>;
  removeApiKey(): Promise<void>;
  claudeCodeStatus(): Promise<ClaudeCodeStatusView>;
  codexStatus(): Promise<CodexStatusView>;
  summaryStyle(): Promise<SummaryStyleView>;
  setSummaryStyle(style: string): Promise<SummaryStyleView>;
  setSummaryTemplate(template: string): Promise<SummaryStyleView>;
  summaryVocabulary(): Promise<SummaryVocabularyView>;
  /** The mock's whole-list write (its case table and the transcript's word actions use it;
   * not an `Ipc` command: the page edits one word at a time, T11.3e). */
  setSummaryVocabulary(words: string[]): Promise<SummaryVocabularyView>;
  addSummaryVocabularyWord(text: string): Promise<SummaryVocabularyAdded>;
  removeSummaryVocabularyWord(word: string): Promise<SummaryVocabularyView>;
}

/** An invisible formatting character (Unicode Cf: zero-width characters, text-direction marks)
 * in a Dictionary word or the summary style (T12.46; core `prompt::format_chars`). */
const INVISIBLE_IN_WORD =
  "A word cannot hold invisible characters such as zero-width spaces or text-direction marks.";
const INVISIBLE_IN_STYLE =
  "The summary style cannot hold invisible characters such as zero-width spaces or text-direction marks.";

/** The words as stored, with the app's rules and messages (`Vocabulary::new`, after the
 * runtime drops the quotes at each word's ends, `withoutEndQuotes`, T12.78): a control or
 * invisible formatting character refuses the list; each word is trimmed with inner white space joined, empty ones
 * and repeats in another case are dropped (the first spelling wins), then the limits apply. */
function checkVocabulary(words: string[]): string[] {
  const kept: string[] = [];
  const folded = new Set<string>();
  let total = 0;
  for (const raw of words.map(withoutEndQuotes)) {
    if (/\p{Cc}/u.test(raw)) fail("invalid_setting", "A word can hold only text, with no line breaks or tabs.");
    if (/\p{Cf}/u.test(raw)) fail("invalid_setting", INVISIBLE_IN_WORD);
    const word = raw
      .split(/\p{White_Space}+/u)
      .filter((p) => p !== "")
      .join(" ");
    if (word === "") continue;
    const n = [...word].length;
    if (n > MAX_VOCABULARY_WORD_CHARS) {
      fail("invalid_setting", `A word can have at most ${MAX_VOCABULARY_WORD_CHARS} characters; this one has ${n}.`);
    }
    const key = word.toLowerCase();
    if (folded.has(key)) continue;
    folded.add(key);
    total += n;
    kept.push(word);
  }
  if (kept.length > MAX_VOCABULARY_WORDS) {
    fail("invalid_setting", `The list can hold at most ${MAX_VOCABULARY_WORDS} words; this one has ${kept.length}.`);
  }
  if (total > MAX_VOCABULARY_CHARS) {
    fail("invalid_setting", `The list can have at most ${MAX_VOCABULARY_CHARS} characters in all; this one has ${total}.`);
  }
  return kept;
}

/** The style as stored, with the app's rules and messages (`SummaryStyle::new`): control
 * characters other than tabs and line breaks are refused, and so are invisible formatting
 * characters, CR LF becomes LF, the text is
 * trimmed and may hold at most `MAX_STYLE_CHARS` characters. */
function checkStyle(text: string): string {
  if (/[\u0000-\u0008\u000b\u000c\u000e-\u001f\u007f-\u009f]/.test(text)) {
    fail("invalid_setting", "The summary style can hold only text, line breaks and tabs.");
  }
  if (/\p{Cf}/u.test(text)) fail("invalid_setting", INVISIBLE_IN_STYLE);
  const style = rustTrim(text.replace(/\r\n?/g, "\n"));
  const n = [...style].length;
  if (n > MAX_STYLE_CHARS) {
    fail("invalid_setting", `The summary style can be at most ${MAX_STYLE_CHARS} characters; this one has ${n}.`);
  }
  return style;
}

/** `text` trimmed as Rust's `str::trim` does: Unicode White_Space only. JavaScript's `trim` and
 * `\s` also take U+FEFF, which Rust keeps. */
function rustTrim(text: string): string {
  return text.replace(/^\p{White_Space}+|\p{White_Space}+$/gu, "");
}

/** The length Rust's `str::len` gives: UTF-8 bytes, which its name limits count. */
function utf8Length(text: string): number {
  return new TextEncoder().encode(text).length;
}

/** The longest endpoint address (`earshot_runtime::summary_settings`'s `MAX_URL`), in bytes. */
const MAX_URL = 2048;

const fail = (kind: string, message: string): never => {
  throw new IpcFailure({ kind, message, retryable: false });
};

/** The parsed URL, or null when it is not one. */
function parse(url: string): URL | null {
  try {
    return new URL(url);
  } catch {
    return null;
  }
}

function checkUrl(url: string, provider: SummarySettingsValue["provider"]): void {
  const bad = (why: string): never => fail("invalid_setting", `This address cannot be used: ${why}.`);
  if (utf8Length(url) > MAX_URL) bad(`it is longer than ${MAX_URL} characters`);
  const u = parse(url);
  if (u === null) bad("not a valid URL: relative URL without a base");
  const parsed = u as URL;
  const scheme = parsed.protocol.replace(/:$/, "");
  if (scheme !== "http" && scheme !== "https") bad(`scheme \`${scheme}\` is not allowed (use http or https)`);
  if (parsed.username !== "" || parsed.password !== "") bad("the URL must not contain a user name or password");
  if (parsed.search !== "" || parsed.hash !== "" || url.includes("?") || url.includes("#")) {
    bad("it must not contain a query (?) or a fragment (#)");
  }
  const path = parsed.pathname.replace(/\/+$/, "");
  if (provider === "Anthropic" && path !== "") {
    bad(`use the address without a path, for example ${MOCK_ANTHROPIC_URL}`);
  }
  if (provider === "OpenAiCompatible" && path.endsWith("/chat/completions")) {
    bad("use the address without /chat/completions, for example http://127.0.0.1:8080/v1");
  }
  if (scheme === "http" && !isLocalHost(parsed.hostname)) {
    bad("plain http is only allowed to this computer or the local network; use https");
  }
  // T14.31: the Anthropic key goes over plain http only to this computer
  // (`earshot_net::is_loopback_url`).
  if (provider === "Anthropic" && scheme === "http" && !isLoopbackHost(parsed.hostname)) {
    bad("an API key is sent over plain http only to this computer; use https");
  }
}

/** The host and port a key is bound to for `url` (`summary_settings::key_address`), null when it
 * is not a URL. */
function keyAddressOf(url: string): string | null {
  const u = parse(url);
  if (u === null) return null;
  const port = u.port !== "" ? u.port : u.protocol === "https:" ? "443" : u.protocol === "http:" ? "80" : "";
  return port === "" ? null : `${u.hostname.toLowerCase()}:${port}`;
}

/** Whether `host` (a URL's `hostname`) is this computer only: `localhost`, 127/8, `[::1]` or
 * the IPv4-mapped loopback (the mock's copy of `earshot_net::is_loopback_url`). */
function isLoopbackHost(host: string): boolean {
  const h = host.toLowerCase();
  if (h === "localhost" || h === "[::1]") return true;
  if (/^127\.\d+\.\d+\.\d+$/.test(h)) return true;
  // WHATWG URL writes the IPv4-mapped form in hex: [::ffff:7f00:1].
  return /^\[::ffff:7f[0-9a-f]{2}:[0-9a-f]{1,4}\]$/.test(h);
}

function validate(s: SummarySettingsValue): SummarySettingsValue {
  const url = rustTrim(s.url);
  const model = rustTrim(s.model);
  // Counted in characters (Rust `chars().count()`), as the message says.
  if ([...model].length > 200 || /\p{Cc}/u.test(model)) {
    fail("invalid_setting", "The model name must be at most 200 characters, without line breaks.");
  }
  const claude_model = rustTrim(s.claude_model);
  // The agent CLIs' name limits count characters (Rust `chars().count()`), as their messages say.
  if ([...claude_model].length > 200) {
    fail("invalid_setting", "This Claude Code model name cannot be used: it is longer than 200 characters.");
  }
  if (claude_model.startsWith("-")) {
    fail("invalid_setting", "This Claude Code model name cannot be used: it must not start with a hyphen.");
  }
  if (!/^[A-Za-z0-9._:\[\]-]*$/.test(claude_model)) {
    fail(
      "invalid_setting",
      "This Claude Code model name cannot be used: use only letters, digits, hyphens, dots, colons and square brackets.",
    );
  }
  // Codex (`earshot_llm::codex::check_model`): a letter or digit, then up to 63 of
  // letters, digits and `._-`.
  const codex_model = rustTrim(s.codex_model);
  if ([...codex_model].length > 64) {
    fail("invalid_setting", "This Codex model name cannot be used: it is longer than 64 characters.");
  }
  if (codex_model !== "" && !/^[A-Za-z0-9]/.test(codex_model)) {
    fail("invalid_setting", "This Codex model name cannot be used: it must start with a letter or digit.");
  }
  if (!/^[A-Za-z0-9._-]*$/.test(codex_model)) {
    fail(
      "invalid_setting",
      "This Codex model name cannot be used: use only letters, digits, hyphens, dots and underscores.",
    );
  }
  if (url !== "") checkUrl(url, s.provider);
  if (s.writer === "OwnEndpoint") {
    if (url === "") fail("invalid_setting", "Enter the endpoint's address.");
    if (model === "") fail("invalid_setting", "Enter the model name the endpoint expects.");
  }
  return { ...s, url, model, claude_model, codex_model };
}

/** The settings rules alone, storing nothing: throws the app's refusal (`summary_settings::validate`).
 * The order mock checks a write with it before anything is stored. */
export function checkSummarySettings(s: SummarySettingsValue): void {
  validate(s);
}

function view(s: SummarySettingsValue): SummarySettingsView {
  const u = s.url === "" ? null : parse(s.url);
  const host = u === null ? null : u.hostname.replace(/^\[|\]$/g, "");
  return {
    value: { ...s },
    unknown: [],
    endpoint_host: host,
    endpoint_local: host !== null && isLocalHost(host),
    live_unavailable: s.writer === "OnThisComputer" ? null : LIVE_NEEDS_LOCAL,
    anthropic_url: MOCK_ANTHROPIC_URL,
  };
}

/** The Summaries page of the mock `Ipc`. */
export function createSummariesMock(
  data: SummariesMockData = {},
  machine: SampleMachine = "surface",
  persons: () => PersonItem[] = () => [],
  wordsDamaged: () => boolean = () => false,
): SummariesMock {
  let settings: SummarySettingsValue = {
    writer: "OnThisComputer",
    provider: "OpenAiCompatible",
    url: "",
    model: "",
    live: false,
    claude_model: "",
    claude_effort: null,
    codex_model: "",
    ...data.settings,
  };
  let keySaved = data.apiKeySaved ?? false;
  let keyUnreadable = data.keyUnreadable ?? false;
  const anthropicAddress = (): string | null =>
    keyAddressOf(settings.provider === "Anthropic" && settings.url !== "" ? settings.url : MOCK_ANTHROPIC_URL);
  // The host and port the key was saved for (T14.31, `summary_settings::bind_api_key`): a key
  // the mock starts with was saved for the starting settings; null as for a key saved before
  // T14.31, which counts as saved for the Anthropic API address only.
  let keyAddress: string | null = keySaved && data.apiKeyFromBefore !== true ? anthropicAddress() : null;
  let style = data.style ?? "";
  let template = data.template ?? "standard";
  const styleView = (): SummaryStyleView => ({
    style,
    unknown: [],
    unknown_template: [],
    max_chars: MAX_STYLE_CHARS,
    template,
    templates: SUMMARY_TEMPLATES.map((t) => ({ ...t })),
  });
  let vocabulary = checkVocabulary(data.vocabulary ?? []);
  const notInUse = data.notInUse ?? 0;
  const vocabularyView = (): SummaryVocabularyView => ({
    words: [...vocabulary],
    unknown: [],
    max_words: MAX_VOCABULARY_WORDS,
    max_word_chars: MAX_VOCABULARY_WORD_CHARS,
    max_chars: MAX_VOCABULARY_CHARS,
    not_in_use: notInUse,
    not_in_use_note: notInUseNote(notInUse),
    people_left_out: peopleLeftOut(persons()),
    people_left_out_note: peopleLeftOutNote(peopleLeftOut(persons())),
  });
  const store = () => {
    if (data.keyStoreError !== undefined) {
      fail("api_key", keyStoreFailed(data.keyStoreError));
    }
  };
  return {
    summarySettings: async () => view(settings),
    setSummarySettings: async (s) => {
      settings = validate(s);
      return view(settings);
    },
    setApiKey: async (key) => {
      const k = key.trim();
      if (k === "") fail("invalid_setting", "This API key cannot be saved: it is empty.");
      if (/[\s\u0000-\u001f\u007f]/.test(k)) {
        fail("invalid_setting", "This API key cannot be saved: it holds spaces or line breaks; paste only the key.");
      }
      store();
      keySaved = true;
      keyAddress = anthropicAddress();
    },
    // A key saved for another address reads as none (T14.31, `summary_settings::api_key_bound`).
    hasApiKey: async () => {
      store();
      if (keyUnreadable) {
        fail(KEY_UNREADABLE_KIND, KEY_UNREADABLE_MESSAGE);
      }
      const here = anthropicAddress();
      return keySaved && here !== null && here === (keyAddress ?? keyAddressOf(MOCK_ANTHROPIC_URL));
    },
    removeApiKey: async () => {
      store();
      keyUnreadable = false;
      keySaved = false;
      keyAddress = null;
    },
    claudeCodeStatus: async () => ({ ...(data.claudeCode ?? CLAUDE_CODE_STATUS[machine]) }),
    codexStatus: async () => ({ ...(data.codex ?? CODEX_STATUS[machine]) }),
    summaryStyle: async () => styleView(),
    setSummaryStyle: async (text) => {
      style = checkStyle(text);
      return styleView();
    },
    setSummaryTemplate: async (value) => {
      if (!SUMMARY_TEMPLATES.some((t) => t.value === value)) fail("invalid_setting", UNKNOWN_TEMPLATE);
      template = value;
      return styleView();
    },
    summaryVocabulary: async () => vocabularyView(),
    setSummaryVocabulary: async (words) => {
      vocabulary = checkVocabulary(words);
      return vocabularyView();
    },
    // `vocabulary::add_entry` and `remove_entry` (T11.3e): one word, the stored list read here.
    addSummaryVocabularyWord: async (text) => {
      const [word] = checkVocabulary([text]);
      if (word === undefined) fail("invalid_setting", table.messages.not_a_word);
      if (vocabulary.some((w) => w.toLowerCase() === word.toLowerCase())) {
        return { added: false, view: vocabularyView() };
      }
      if (wordsDamaged()) fail(DAMAGED_KIND, DAMAGED_COPY.refusal);
      if (notInUse > 0) fail("invalid_setting", table.messages.add_not_in_use);
      vocabulary = checkVocabulary([...vocabulary, word]);
      return { added: true, view: vocabularyView() };
    },
    removeSummaryVocabularyWord: async (word) => {
      if (wordsDamaged()) fail(DAMAGED_KIND, DAMAGED_COPY.refusal);
      const wanted = withoutEndQuotes(word).split(/\p{White_Space}+/u).filter((t) => t !== "").join(" ").toLowerCase();
      vocabulary = vocabulary.filter((w) => w.toLowerCase() !== wanted);
      return vocabularyView();
    },
  };
}
