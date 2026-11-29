// Pure helpers of the meeting detail screen (docs/ui-design.md "Meeting detail").

import {
  IpcFailure,
  type LinkChoice,
  type MeetingDetail,
  type PersonItem,
  type RememberOutcome,
  type SpeakerCard,
  type SummaryView,
  errorText,
} from "../ipc";
import { ORDER_COPY, fillCopy } from "../ipc/summaryOrder";
import { clock } from "../meeting/liveMeeting";
import { clockTime } from "../shell/meetings";
import { UNFINISHED_ELSEWHERE_COPY } from "../shell/unfinishedElsewhereCopy";
import { RECORDED_ELSEWHERE_COPY } from "./recordedElsewhereCopy";

/** How long "Copy summary" says "Copied". */
export const COPIED_MS = 2_000;

/** A summary as plain Markdown (T9.8): TL;DR, Decisions, Actions, Notes (each topic `###`,
 * T14.70), Open questions.
 * Empty sections are left out; citations, the title and the transcript are never included.
 * "" when the summary holds nothing. */
export function summaryMarkdown(s: SummaryView): string {
  const line = (text: string) => text.trim().replace(/\s*\n\s*/g, " ");
  const bullets = (items: string[]) =>
    items
      .map(line)
      .filter((item) => item !== "")
      .map((item) => `- ${item}`)
      .join("\n");
  const section = (heading: string, body: string) => {
    if (body === "") return null;
    return heading === "" ? body : `## ${heading}\n\n${body}`;
  };
  const action = (a: SummaryView["actions"][number]) => {
    const task = line(a.task);
    if (task === "") return "";
    const owner = line(a.owner);
    const due = a.due === null ? "" : line(a.due);
    return `${owner === "" ? "" : `${owner}: `}${task}${due === "" ? "" : ` (by ${due})`}`;
  };
  // The topic sections under one "## Notes", each topic "###", as the page and the Obsidian
  // note show them (T14.70); no Notes heading when no topic holds anything. A topic whose heading
  // is blank keeps its own "### " with an empty title, as the export writes it, so its bullets
  // never join the topic before it.
  const topics = s.notes
    .map((n) => {
      const body = bullets(n.bullets.map((b) => b.text));
      if (body === "") return null;
      return `### ${line(n.heading)}\n\n${body}`;
    })
    .filter((t) => t !== null);
  const sections = [
    section("TL;DR", s.tldr.trim()),
    section("Decisions", bullets(s.decisions.map((d) => d.text))),
    section("Actions", bullets(s.actions.map(action))),
    section("Notes", topics.join("\n\n")),
    section("Open questions", bullets(s.open_questions)),
  ].filter((part) => part !== null);
  return sections.length === 0 ? "" : `${sections.join("\n\n")}\n`;
}

/** A new summary being written while the page shows (T14.66): here (`on` null) or on another
 * computer (`on` its name). */
export interface SummaryWriting {
  on: string | null;
}

/** The header's second line: "Mon 2 Nov 09:30 · 42 min · Call · Final transcript · Summary by
 * Qwen 3.5 9B · Transcribed on GPU (CUDA)"; after the user edited the summary "Summary by
 * Qwen 3.5 9B (edited)" (T12.43). The writer comes named by Rust (`summary::writer_name`).
 * While a new summary is written (`writing`), it says so after the summary's writer (T14.66). */
export function headerLine(d: MeetingDetail, writing: SummaryWriting | null = null): string {
  const h = d.header;
  const date = new Date(h.started_at_ms).toLocaleDateString(undefined, {
    weekday: "short",
    day: "numeric",
    month: "short",
  });
  const parts = [`${date} ${clockTime(h.started_at_ms)}`];
  if (h.duration_ms !== null) parts.push(`${Math.max(1, Math.round(h.duration_ms / 60_000))} min`);
  // Not finished on another device (T10.8h): its length is not here yet.
  if (d.state === "UnfinishedElsewhere") parts.push(UNFINISHED_ELSEWHERE_COPY.list);
  parts.push(h.mode === "Call" ? "Call" : "In the room");
  if (h.transcript === "Final") parts.push("Final transcript");
  if (h.transcript === "Draft") parts.push("Draft transcript");
  if (h.summary_writer !== null) {
    parts.push(`Summary by ${h.summary_writer}${h.summary_edited ? " (edited)" : ""}`);
  }
  if (writing !== null) {
    parts.push(
      writing.on === null
        ? ORDER_COPY.in_progress.here
        : fillCopy(ORDER_COPY.in_progress.on, { device: writing.on }),
    );
  }
  if (h.transcript_backend !== null) parts.push(`Transcribed on ${h.transcript_backend}`);
  return parts.join(" · ");
}

/** The summary tab's line on the last handover to Claude Code (T7.4ga) or Codex (T7.4gc):
 * "Handed to Claude Code: 5,324 characters at 14:02"; null when the meeting has none. */
export function handoverLine(d: MeetingDetail): string | null {
  const last = d.handovers.at(-1);
  if (last === undefined) return null;
  const to = last.cli === "codex" ? "Codex" : "Claude Code";
  return `Handed to ${to}: ${last.characters.toLocaleString("en-GB")} characters at ${clockTime(last.at_ms)}`;
}

/** Where a speaker came from, as the panel says it. */
export function sourceLabel(s: SpeakerCard): string {
  switch (s.source) {
    case "Mic":
      return "Mic";
    case "FarEnd":
      return "Computer audio";
    case "Voiceprint":
      return "Matched voiceprint";
  }
}

/** A transcript time (meeting time). */
export function rowTime(ms: number): string {
  return clock(ms);
}

/** Voices that still need a name. */
export function voicesToName(d: MeetingDetail): number {
  return d.speakers.filter((s) => s.needs_name).length;
}

/** The Speakers button's badge: "1 needs a name", "2 need names". */
export function voicesBadge(n: number): string {
  return n === 1 ? "1 needs a name" : `${n} need names`;
}

/** The Speakers panel's three lists (T12.19): voices that need a name, voices with one (the
 * user, linked and recognised voices) and voices the user ignored, each in meeting order. */
export function speakerGroups(d: MeetingDetail): {
  unnamed: SpeakerCard[];
  named: SpeakerCard[];
  ignored: SpeakerCard[];
} {
  return {
    unnamed: d.speakers.filter((s) => s.needs_name),
    named: d.speakers.filter((s) => !s.needs_name && !s.ignored),
    ignored: d.speakers.filter((s) => !s.needs_name && s.ignored),
  };
}

/** A voice the final pass named from a stored voiceprint ("Recognised"). */
export function recognised(s: SpeakerCard): boolean {
  return s.source === "Voiceprint";
}

/** Plain copy for a failed call. A `busy` refusal says what is busy in Rust's own fixed copy
 * (a job of this meeting, the model check, the benchmark, ...), so it is shown as sent. */
export function failureText(e: unknown): string {
  if (e instanceof IpcFailure) {
    if (e.error.kind === "meeting_busy") {
      return "This meeting is busy: it is being recorded, processed or deleted. Try again when that has finished.";
    }
    return e.error.message;
  }
  return errorText(e);
}

/** What "Save" on a voice did, in plain copy, by the name it was saved as. Only a
 * remembered voice is recognised in later meetings; every other outcome says why not. */
export function savedText(name: string, outcome: RememberOutcome): string {
  switch (outcome) {
    case "Remembered":
    case "Replaced":
      return `Saved ${name}. Later meetings will recognise this voice.`;
    case "AlreadyRemembered":
      return `Saved ${name}. This voice was already remembered from this meeting.`;
    case "NotEnoughSpeech":
      return `Saved ${name}. They did not speak long enough for their voice to be remembered, so later meetings will not recognise it yet.`;
    case "NoStoredVoice":
      return `Saved ${name}. There is no stored voice for them yet: voices are kept once the meeting has been processed.`;
    case "RecordedElsewhere":
      return RECORDED_ELSEWHERE_COPY.saved_recorded_elsewhere.replace("{name}", () => name);
    case "Unsupported":
      return `Saved ${name}. The speaker model in use cannot remember voices, so no voiceprint was kept.`;
  }
}

/** No recording of the meeting is there to use: another device recorded it (T10.8f) or has not
 * finished it there (T10.8h), it was recorded here and its recordings were deleted (audio retention, or
 * by hand), or Earshot closed during it and start-up recovery (T9.18) gave it no audio (none was
 * saved, or recovery could not read it this time). While it
 * records or is being finished, nothing is gone. */
export function recordingsGone(detail: MeetingDetail): boolean {
  return (
    !detail.audio_kept &&
    (detail.state === "Ready" ||
      detail.state === "Unprocessed" ||
      detail.state === "Interrupted" ||
      detail.state === "UnfinishedElsewhere")
  );
}

/** The speaker card's line when there is no recording to play (T10.8f): a meeting another device
 * recorded says so, since its recording stays there; otherwise this device no longer keeps it. */
export function noAudioNote(detail: MeetingDetail): string {
  return detail.recorded_elsewhere
    ? RECORDED_ELSEWHERE_COPY.recorded_elsewhere
    : RECORDED_ELSEWHERE_COPY.no_audio_here;
}

/** Why Re-transcribe is unavailable, for a meeting [`recordingsGone`] says so of: one copy for
 * every case (T14.55). An Interrupted meeting has no usable audio at this start (none was saved,
 * or recovery could not read it and tries again at the next start), and a Ready one's was not
 * kept; the copy claims neither cause. */
export const RECORDING_GONE_TIP = "Recording not available";

/** The name of the person speaker `s` is linked to now, before an edit changes it. */
export function personNameOf(detail: MeetingDetail | null, s: string): string | null {
  return detail?.speakers.find((c) => c.id === s)?.person?.name ?? null;
}

/** The name `choice` links to: a new person's typed name, or the listed person's. */
export function choiceName(choice: LinkChoice, persons: PersonItem[]): string {
  return choice.kind === "New" ? choice.name.trim() : (persons.find((p) => p.id === choice.person)?.name ?? "");
}

/** Whether `outcome` keeps the voice saved (a success notice; any other outcome is information). */
export function voiceKept(outcome: RememberOutcome): boolean {
  return outcome === "Remembered" || outcome === "Replaced" || outcome === "AlreadyRemembered";
}

/** What an export says once the note is written: its path inside the vault (the desktop's
 * and the phone's one wording, T10.5c). */
export function exportedText(notePath: string): string {
  return `Exported to ${notePath}`;
}
