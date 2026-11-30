// The phone's screens (T10.2b2, decided by the owner 2026-11-28): bottom tabs Meetings | Record |
// Settings with Record in the middle; the meeting list and a meeting's Summary and Transcript,
// read-only, through the desktop's own pieces, and its Speakers (T10.2c: play, name or link,
// Save, Not <name>, ignore) through the desktop's Speakers panel; Export (T10.5c) writes the note
// to the vault folder, or hands it to the share sheet when none is chosen. Record starts the
// phone's recorder and shows the recording screen (T10.4h: elapsed time, the mic level and voice
// activity, Stop); since T10.4 it records an in-person meeting kept on the phone, and Save voice
// works on the meetings it recorded. Since T10.4m a meeting whose cleanup did not complete offers
// Finish on its page, and since T10.4n the meeting list says once that a recording the app was
// closed during was saved (the desktop's notice). Everything goes through `usePhoneIpc`, which
// offers only the commands `earshot-android` registers.

import {
  Body1,
  Body1Strong,
  Button,
  Caption1,
  Field,
  Input,
  MessageBar,
  MessageBarActions,
  MessageBarBody,
  MessageBarTitle,
  Radio,
  RadioGroup,
  ProgressBar,
  Spinner,
  Subtitle2,
  Switch,
  Tab,
  TabList,
  Title2,
  makeStyles,
  mergeClasses,
  tokens,
  useFocusFinders,
} from "@fluentui/react-components";
import {
  Component,
  type MutableRefObject,
  type ReactNode,
  createContext,
  useCallback,
  useContext,
  useEffect,
  useId,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";

import {
  type Citation,
  IpcProvider,
  type LinkChoice,
  type MeetingDetail,
  type MeetingListItem,
  type PersonItem,
  type PhoneAppIpc,
  type PhoneFinishView,
  type PhoneIpc,
  type PhoneModelItem,
  type PhoneModelsView,
  type PhoneRecordingState,
  type PhoneRecordingView,
  type PhoneVaultView,
  type RecoveredRecording,
  IpcFailure,
  type SyncDeviceView,
  type SyncEvent,
  type SyncView,
  errorText,
} from "../ipc";
import { ReadOnlySummary, ReadOnlyTranscript, WAITING_TITLE } from "../detail/MeetingDetailView";
import { SpeakersPanel } from "../detail/SpeakersPanel";
import { choiceName, exportedText, headerLine, personNameOf, voiceKept } from "../detail/detail";
import { ReexportQuestion } from "../detail/ReexportQuestion";
import { PHONE_DAMAGED_COPY } from "../ipc/damagedCopy";
import { DamageBanner, DamagedDetails, useDamageBanner } from "../shell/DamagedDetails";
import { useSamplePlayer } from "../detail/samplePlayer";
import { linkedText, notThisPersonText, savedVoiceText } from "../detail/voiceSampleCopy";
import { scrollLineIntoView } from "../detail/scrollLine";
import { useLocalDay } from "../meeting/hooks";
import { clock, meterValue } from "../meeting/liveMeeting";
import { RECOVERED_TITLE, clockTime, displayTitle, groupByDay, recoveredText, secondaryLine } from "../shell/meetings";
import { CrashScreen } from "../shell/RootErrorBoundary";
import { UNFINISHED_ELSEWHERE_COPY } from "../shell/unfinishedElsewhereCopy";
import { type Timer, realTimer } from "../time";
import { EarshotThemeProvider, type ThemeChoice, useThemeChoice } from "../theme/EarshotThemeProvider";
import {
  MODELS_POLL_MS,
  PHONE_MODELS_HEADING,
  toDownloadLine,
  PHONE_MODELS_INTRO,
  PHONE_MODEL_REMOVE,
  PHONE_MODEL_STOP,
  downloadLabel,
  modelButtonName,
  modelStateLine,
} from "./models";
import syncTable from "../../../../fixtures/ui/sync_copy_cases.json";
import {
  ORDER_COPY,
  type OnlineRowView,
  type PhoneServiceChoice,
  type PhoneSummariesView,
  type StepChoice,
  type StepView,
  type SummarySettingsValue,
  fillCopy,
  sameStep,
  stepKey,
} from "../ipc";
import { EndpointForm, type RowControl, ServicePicker, WriterRow } from "../settings/SummariesPage";
import { type JoinState, JoinWithCodeForm, deviceState } from "../settings/SyncPage";
import type { NameSaved, SyncForm } from "../settings/useSync";

/** What the recording screen says of what it records (T10.4: meetings are kept on the phone;
 * replaces T10.4h's interim line). */
export const RECORD_KEPT =
  "Meetings you record are kept on this phone and listed under Meetings. Earshot finishes the transcript and finds the speakers after you stop.";
/** The recording screen's words while the recorder starts. */
export const RECORD_STARTING = "Starting";
/** What the recording screen says once a recording has ended. */
export const RECORD_STOPPED = "Recording stopped.";
/** The button that starts a recording from the recording screen. */
export const RECORD_START = "Record";
/** The same button once a recording has ended or a start was refused. */
export const RECORD_AGAIN = "Record again";
/** How often the recording screen asks Rust what it shows while a recording is on (a
 * judgement: the level changes every 100 ms on the Rust side). */
export const RECORD_POLL_MS = 200;
/** How often it asks while a meeting's cleanup runs and nothing records, so the cleanup's note
 * shows without reopening the screen (the owner, 2026-11-29). */
export const FINISHING_POLL_MS = 5_000;

/** What a meeting's page says when its cleanup did not complete (T10.4m): the recording is kept,
 * but its transcript is the live draft and its speakers are not found. */
export const PHONE_FINISH_INTRO =
  "Earshot did not finish the transcript of this meeting, so its speakers are not found yet.";
/** The button that finishes it. */
export const PHONE_FINISH = "Finish meeting";
/** What the page says while a cleanup runs on the meeting (a finish, or the cleanup after its
 * recording). */
export const PHONE_FINISHING = "Finishing the transcript and finding the speakers.";

/** The about line on Settings. */
export const PHONE_ABOUT = "Earshot for Android, an early version.";

/** The About part's button and the heading of the page it opens: the third-party notices the APK
 * carries (T10.6d), read from the APK when the page opens. */
export const PHONE_NOTICES = "Third-party notices";

/** The line under that heading. */
export const PHONE_NOTICES_INTRO = "Earshot is built with the software listed below, each under its own licence.";

/** What the theme's "System" does on the phone. */
export const PHONE_THEME_SYSTEM = "System follows the light or dark setting of your phone.";

/** The detail's note on a summary that cites lines of an earlier transcript (the desktop's note
 * offers Re-summarise; the phone only says so). */
export const PHONE_STALE_TRANSCRIPT = "This summary is out of date: it refers to lines of an earlier transcript.";

/** The detail's note on a summary that uses a speaker's earlier name. */
export const PHONE_STALE_NAMES = "This summary is out of date: it uses a speaker's earlier name.";

/** The bold lead of the detail's note on a meeting kept on the user's own devices (T12.13). */
export const PHONE_KEPT_LOCAL_LEAD = "Kept private:";

/** The note's whole sentence, the owner's wording (2026-11-28): the phone writes no summary, so
 * it names no writer to allow. */
export const PHONE_KEPT_LOCAL = `${PHONE_KEPT_LOCAL_LEAD} summarised only on your own devices.`;

/** The Android Back (T10.2d): called with what to do on a press, returns a function that stops
 * listening. The phone listens only while a meeting is open, so on the list Android does what
 * it normally does. `androidBackButton` in the app; none in the browser preview. */
export type BackButton = (onBack: () => void) => () => void;

/** The about line's version, as Settings shows it. */
export function versionLine(version: string): string {
  return `Version ${version}`;
}

/** What the list says when the phone holds no meeting. */
export const NO_MEETINGS = "No meetings on this phone yet.";

/** A list row's second line: the date and start time, and the length. No work state of this
 * process (T10.2b2, review of T10.2b1a): `MeetingState` and `new_summary` come from this
 * process's activity and this device's records, so for a meeting synced from another device they
 * would mislead (Interrupted while it records elsewhere, Unprocessed when its final pass found no
 * speech), and the phone shows the desktop's line for a settled meeting, except a meeting not
 * finished on another device (T10.8h), said as on the desktop. Since T10.9 asks the phone's
 * computers for its summaries, a summary being written on another computer is said as on the
 * desktop too ("Summarising on another computer...", from this phone's own request, T10.9b). */
export function phoneLine(m: MeetingListItem, timeOnly = false): string {
  const state = m.state === "UnfinishedElsewhere" ? m.state : "Ready";
  return secondaryLine({ ...m, state, new_summary: false }, undefined, timeOnly);
}

/** The groups whose heading already says the day, so their rows show only the time (T10.2d). */
const DAY_GROUPS = new Set(["today", "yesterday"]);

/** What Settings says of the Obsidian vault folder (T10.5bc). */
export const PHONE_VAULT_INTRO = "The folder of your Obsidian vault on this phone.";
/** What Settings says while no vault folder is chosen. */
export const PHONE_VAULT_NONE = "No folder chosen.";
/** What Settings says when the chosen folder cannot be written to (the grant was taken back, or
 * the folder is gone). */
export const PHONE_VAULT_LOST = "Earshot can no longer write to this folder. Choose it again.";
/** The chosen vault folder, as Settings shows it. */
export function vaultFolderLine(name: string): string {
  return `Folder: ${name}`;
}
/** The vault part's buttons. */
export const PHONE_VAULT_CHOOSE = "Choose folder";
export const PHONE_VAULT_CLEAR = "Clear";

/** The meeting page's Export button (T10.5c): to the vault folder, or the share sheet when none
 * is chosen. */
export const PHONE_EXPORT = "Export";

/** The phone's whole `Ipc`, with its own commands (`PhoneRoot` provides it). */
const PhoneIpcContext = createContext<PhoneAppIpc | null>(null);

/** The phone's `Ipc`: only what `earshot-android` registers can be called from here. */
function usePhoneIpc(): PhoneIpc {
  const ipc = useContext(PhoneIpcContext);
  if (ipc === null) throw new Error("usePhoneIpc needs a PhoneRoot above it");
  return ipc;
}

/** The smallest touch target (Android's 48 dp guidance, at least 44 px). */
const TOUCH = "48px";

/** The round Record button's size, and how far it rises above the bar. Every scrolling page
 * keeps `CIRCLE_RISE` of extra room at its end, so its last line can scroll clear of the circle
 * (a tap there would press Record). */
export const CIRCLE_SIZE = "64px";
export const CIRCLE_RISE = "28px";

const useStyles = makeStyles({
  app: {
    height: "100%",
    display: "flex",
    flexDirection: "column",
    backgroundColor: tokens.colorNeutralBackground1,
    color: tokens.colorNeutralForeground1,
  },
  page: {
    flexGrow: 1,
    minHeight: 0,
    overflowY: "auto",
    boxSizing: "border-box",
    paddingTop: `max(${tokens.spacingVerticalL}, env(safe-area-inset-top))`,
    paddingLeft: `max(${tokens.spacingHorizontalL}, env(safe-area-inset-left))`,
    paddingRight: `max(${tokens.spacingHorizontalL}, env(safe-area-inset-right))`,
    paddingBottom: `calc(${tokens.spacingVerticalL} + ${CIRCLE_RISE})`,
    display: "flex",
    flexDirection: "column",
    gap: tokens.spacingVerticalM,
  },
  heading: {
    margin: 0,
    overflowWrap: "anywhere",
  },
  muted: {
    color: tokens.colorNeutralForeground3,
  },
  group: {
    display: "flex",
    flexDirection: "column",
    gap: tokens.spacingVerticalXS,
  },
  groupHeading: {
    margin: 0,
    color: tokens.colorNeutralForeground3,
  },
  list: {
    listStyleType: "none",
    margin: 0,
    padding: 0,
    display: "flex",
    flexDirection: "column",
  },
  row: {
    width: "100%",
    minHeight: "56px",
    boxSizing: "border-box",
    display: "flex",
    flexDirection: "column",
    alignItems: "flex-start",
    justifyContent: "center",
    gap: tokens.spacingVerticalXXS,
    paddingTop: tokens.spacingVerticalS,
    paddingBottom: tokens.spacingVerticalS,
    paddingLeft: tokens.spacingHorizontalS,
    paddingRight: tokens.spacingHorizontalS,
    border: "none",
    borderRadius: tokens.borderRadiusMedium,
    backgroundColor: "transparent",
    color: "inherit",
    font: "inherit",
    textAlign: "left",
    cursor: "pointer",
    ":active": { backgroundColor: tokens.colorNeutralBackground1Pressed },
    ":focus-visible": {
      outline: `${tokens.strokeWidthThick} solid ${tokens.colorStrokeFocus2}`,
      outlineOffset: "-2px",
    },
  },
  rowTitle: {
    display: "block",
    overflowWrap: "anywhere",
  },
  rowLine: {
    display: "block",
    color: tokens.colorNeutralForeground3,
  },
  // The meeting's title, its line and the tabs stay in view while its content scrolls.
  meetingTop: {
    position: "sticky",
    top: `calc(-1 * max(${tokens.spacingVerticalL}, env(safe-area-inset-top)))`,
    zIndex: 1,
    marginTop: `calc(-1 * max(${tokens.spacingVerticalL}, env(safe-area-inset-top)))`,
    paddingTop: `max(${tokens.spacingVerticalL}, env(safe-area-inset-top))`,
    display: "flex",
    flexDirection: "column",
    gap: tokens.spacingVerticalXS,
    backgroundColor: tokens.colorNeutralBackground1,
    borderBottom: `${tokens.strokeWidthThin} solid ${tokens.colorNeutralStroke2}`,
  },
  back: {
    alignSelf: "flex-start",
    minHeight: TOUCH,
    minWidth: TOUCH,
    marginLeft: `calc(-1 * ${tokens.spacingHorizontalS})`,
  },
  tab: {
    minHeight: TOUCH,
  },
  touch: {
    minHeight: TOUCH,
  },
  touchButton: {
    minHeight: TOUCH,
    minWidth: TOUCH,
  },
  buttons: {
    display: "flex",
    flexWrap: "wrap",
    gap: tokens.spacingHorizontalS,
  },
  // The models section's list (T10.4g): one block per model, its buttons under its lines.
  modelList: {
    listStyleType: "none",
    margin: 0,
    padding: 0,
    display: "flex",
    flexDirection: "column",
    gap: tokens.spacingVerticalM,
  },
  modelRow: {
    display: "flex",
    flexDirection: "column",
    gap: tokens.spacingVerticalXS,
  },
  // The third-party notices (T10.6d): the file as it is, wrapped to the screen's width.
  noticesIntro: {
    paddingBottom: tokens.spacingVerticalS,
  },
  notices: {
    margin: 0,
    paddingTop: tokens.spacingVerticalM,
    whiteSpace: "pre-wrap",
    overflowWrap: "anywhere",
    fontFamily: tokens.fontFamilyMonospace,
    fontSize: tokens.fontSizeBase200,
    lineHeight: tokens.lineHeightBase200,
  },
  // Citations ("[3]") lay out exactly as the desktop's (their own inline width) and get a 48 px
  // touch target from a 48 x 48 `::after` centred on the link, which adds no width or line height.
  // Neighbours' areas overlap; where they do, the later citation takes the tap (accepted).
  meetingBody: {
    "& [data-citation]": {
      position: "relative",
    },
    "& [data-citation]::after": {
      content: '""',
      position: "absolute",
      left: "50%",
      top: "50%",
      width: TOUCH,
      height: TOUCH,
      transform: "translate(-50%, -50%)",
    },
    display: "flex",
    flexDirection: "column",
    gap: tokens.spacingVerticalM,
    minWidth: 0,
  },
  radio: {
    minHeight: TOUCH,
    alignItems: "center",
  },
  section: {
    display: "flex",
    flexDirection: "column",
    gap: tokens.spacingVerticalXS,
  },
  tabs: {
    flexShrink: 0,
    display: "grid",
    gridTemplateColumns: "repeat(3, 1fr)",
    paddingBottom: "env(safe-area-inset-bottom)",
    paddingLeft: "env(safe-area-inset-left)",
    paddingRight: "env(safe-area-inset-right)",
    backgroundColor: tokens.colorNeutralBackground2,
    borderTop: `${tokens.strokeWidthThin} solid ${tokens.colorNeutralStroke2}`,
  },
  tabButton: {
    minHeight: "56px",
    display: "flex",
    flexDirection: "column",
    alignItems: "center",
    justifyContent: "center",
    gap: tokens.spacingVerticalXXS,
    border: "none",
    backgroundColor: "transparent",
    color: tokens.colorNeutralForeground3,
    fontFamily: tokens.fontFamilyBase,
    fontSize: tokens.fontSizeBase200,
    lineHeight: tokens.lineHeightBase200,
    cursor: "pointer",
    ":focus-visible": {
      outline: `${tokens.strokeWidthThick} solid ${tokens.colorStrokeFocus2}`,
      outlineOffset: "-2px",
    },
  },
  tabSelected: {
    color: tokens.colorBrandForeground1,
    fontWeight: tokens.fontWeightSemibold,
  },
  centreButton: {
    justifyContent: "flex-end",
    paddingBottom: tokens.spacingVerticalXS,
    position: "relative",
  },
  centreCircle: {
    position: "absolute",
    top: `-${CIRCLE_RISE}`,
    left: "50%",
    transform: "translateX(-50%)",
    width: CIRCLE_SIZE,
    height: CIRCLE_SIZE,
    borderRadius: tokens.borderRadiusCircular,
    display: "flex",
    alignItems: "center",
    justifyContent: "center",
    backgroundColor: tokens.colorBrandBackground,
    color: tokens.colorNeutralForegroundOnBrand,
    boxShadow: tokens.shadow8,
    border: `4px solid ${tokens.colorNeutralBackground2}`,
    boxSizing: "border-box",
  },
  centreCircleSelected: {
    backgroundColor: tokens.colorBrandBackgroundPressed,
  },
  // The recording screen (T10.4h): the desktop meeting screen's status line, meter and voice dot.
  recordStatus: {
    display: "flex",
    alignItems: "center",
    gap: tokens.spacingHorizontalS,
  },
  recordingDot: {
    width: "10px",
    height: "10px",
    borderRadius: tokens.borderRadiusCircular,
    backgroundColor: tokens.colorStatusDangerBackground3,
    flexShrink: 0,
  },
  clock: {
    marginLeft: "auto",
    fontVariantNumeric: "tabular-nums",
  },
  meter: {
    display: "grid",
    gridTemplateColumns: "48px minmax(0, 1fr) 12px",
    alignItems: "center",
    columnGap: tokens.spacingHorizontalM,
  },
  voiceDot: {
    width: "10px",
    height: "10px",
    borderRadius: tokens.borderRadiusCircular,
    backgroundColor: tokens.colorNeutralStroke1,
    justifySelf: "center",
  },
  voiceDotOn: {
    backgroundColor: tokens.colorStatusSuccessBackground3,
  },
  danger: {
    backgroundColor: tokens.colorStatusDangerBackground3,
    color: tokens.colorNeutralForegroundOnBrand,
    ":hover": {
      backgroundColor: tokens.colorStatusDangerBackground3Hover,
      color: tokens.colorNeutralForegroundOnBrand,
    },
    ":hover:active": {
      backgroundColor: tokens.colorStatusDangerBackground3Pressed,
      color: tokens.colorNeutralForegroundOnBrand,
    },
  },
  note: {
    flexShrink: 0,
  },
  // The desktop's join form (T10.8d), at the phone's touch size.
  syncForm: {
    "& input": { minHeight: TOUCH },
    "& button": { minHeight: TOUCH, minWidth: TOUCH },
  },
  // Finishing a meeting (T10.4m): its words, then its button.
  finish: {
    display: "flex",
    flexDirection: "column",
    alignItems: "flex-start",
    gap: tokens.spacingVerticalS,
  },
  // The re-export question's buttons (T10.5c): the shared dialog takes this class on its surface.
  dialogTouch: {
    "& button": {
      minHeight: TOUCH,
      minWidth: TOUCH,
    },
  },
  // The Speakers panel as a page of its own (T10.2c): no side border or shading, and every
  // control a 48 px touch target (the panel's own buttons and fields are desktop-sized).
  speakers: {
    "& > aside": {
      borderLeft: "none",
      backgroundColor: "transparent",
      paddingLeft: 0,
      paddingRight: 0,
    },
    "& button": {
      minHeight: TOUCH,
      minWidth: TOUCH,
    },
    "& .fui-Combobox": {
      minHeight: TOUCH,
    },
  },
  // The Summaries section (T10.9b): the desktop's writer rows and endpoint form at the phone's
  // touch size. A tick box's input is already absolutely placed over it, so it is enlarged in
  // place and centred; buttons and fields as the Speakers page's.
  summaries: {
    "& button": {
      minHeight: TOUCH,
      minWidth: TOUCH,
    },
    "& .fui-Select, & .fui-Input": {
      minHeight: TOUCH,
    },
    // The online row's picker (its label above it here) shrinks with the row's text column, so
    // it never runs under the row's up and down buttons on a narrow screen.
    "& li[data-step] .fui-Select, & li[data-step] .fui-Select__select": {
      minWidth: 0,
    },
    // The endpoint form's bars are the desktop's single-line ones: wrapped here, so a bar never
    // widens the form past the screen.
    "& .fui-MessageBarBody": {
      whiteSpace: "normal",
    },
    "& .fui-Checkbox": {
      position: "relative",
    },
    "& .fui-Checkbox__input": {
      width: TOUCH,
      height: TOUCH,
      left: "50%",
      top: "50%",
      transform: "translate(-50%, -50%)",
    },
  },
});

type Section = "meetings" | "record" | "settings";

/** The phone's app: the theme, the error boundary, `ipc` and the shell. `timer` and `now` give
 * the list's day (injected in tests); `children` stands in for the shell (tests). `backButton`
 * goes to `PhoneShell`. */
export function PhoneRoot({
  ipc,
  timer = realTimer,
  now = timer.now,
  backButton,
  children,
}: {
  ipc: PhoneAppIpc;
  timer?: Timer;
  now?: () => number;
  backButton?: BackButton;
  children?: ReactNode;
}) {
  return (
    <EarshotThemeProvider>
      <PhoneErrorBoundary>
        <IpcProvider ipc={ipc}>
          <PhoneIpcContext.Provider value={ipc}>
            {children ?? <PhoneShell timer={timer} now={now} backButton={backButton} />}
          </PhoneIpcContext.Provider>
        </IpcProvider>
      </PhoneErrorBoundary>
    </EarshotThemeProvider>
  );
}

/** The bottom tabs and the page each opens. `backButton`: the Android Back, listened to while a
 * meeting is open (none: only the on-screen arrow closes it). Record is a larger round button
 * raised above the bar, in the middle (T10.2d, the owner's choice 2026-11-28). */
export function PhoneShell({
  timer,
  now,
  backButton,
}: {
  timer: Timer;
  now: () => number;
  backButton?: BackButton;
}) {
  // Holds a tabster reference for the life of the shell, as `AppShell` does: the re-export
  // question unmounts with the meeting page, and without a hold tabster could be disposed with
  // the page still aria-hidden (T7.3d).
  useFocusFinders();
  const styles = useStyles();
  const [section, setSection] = useState<Section>("meetings");
  // What Back closes before the meeting page: the open meeting's question (T10.5c), when one is
  // open. True when it closed something.
  const backFirst = useRef<(() => boolean) | null>(null);
  const [open, setOpen] = useState<MeetingListItem | null>(null);
  // The detail's tab, kept while the app runs so a meeting reopens on the one last used.
  const [tab, setTab] = useState<Tab>("summary");
  // The third-party notices, opened from Settings (T10.6d).
  const [noticesOpen, setNoticesOpen] = useState(false);
  // Damaged items (T10.8e2b): the desktop's banner on every page while the last scan found any,
  // and its Details as a dialog over the page, both in the phone's words and touch size.
  const ipc = usePhoneIpc();
  const [damageShown, setDamageShown] = useDamageBanner(ipc);
  const [damageDetails, setDamageDetails] = useState(false);
  const page = useRef<HTMLElement | null>(null);
  // Details hands focus back to the banner's Details button; when the banner went while it was
  // open (a Repair healed everything), that target is gone, so focus goes to the page, as the
  // desktop's `closeDamageDetails` does.
  const [damageClosedBannerGone, setDamageClosedBannerGone] = useState(false);
  // Read through a ref: the Android Back handler, registered once when Details opened (so Back
  // stays registered exactly while it is open), would otherwise see that render's banner.
  const damageShownRef = useRef(damageShown);
  damageShownRef.current = damageShown;
  const closeDamageDetails = () => {
    setDamageDetails(false);
    if (!damageShownRef.current) setDamageClosedBannerGone(true);
  };
  useEffect(() => {
    if (!damageClosedBannerGone) return;
    setDamageClosedBannerGone(false);
    // Focus is still on the closing dialog's button (it unmounts after this), or already lost.
    const active = document.activeElement;
    if (active === null || active === document.body || active.closest('[role="dialog"]') !== null) {
      page.current?.focus();
    }
  }, [damageClosedBannerGone]);
  const choose = (s: Section) => {
    // Meetings pressed on Meetings goes back to the list, as the system's tabs do, and Settings
    // on Settings from the notices.
    if (s === "meetings" && section === "meetings") setOpen(null);
    if (s === "settings" && section === "settings") setNoticesOpen(false);
    setSection(s);
  };
  const recording = usePhoneRecording(timer);
  const recovered = usePhoneRecovered();
  const meetingShown = section === "meetings" && open !== null;
  const noticesShown = section === "settings" && noticesOpen;
  // What the Android Back closes now, if anything: registered only while there is one. Details
  // closes first.
  const closable = damageDetails ? "damage" : meetingShown ? "meeting" : noticesShown ? "notices" : null;
  useEffect(() => {
    if (closable === null || backButton === undefined) return;
    return backButton(() => {
      if (closable === "damage") return closeDamageDetails();
      if (closable === "notices") return setNoticesOpen(false);
      // The open meeting's question (T10.5c) closes first.
      if (backFirst.current?.() === true) return;
      setOpen(null);
    });
  }, [closable, backButton]);
  return (
    <div className={styles.app}>
      <main className={styles.page} ref={page} tabIndex={-1}>
        {damageShown && (
          <DamageBanner
            copy={PHONE_DAMAGED_COPY}
            className={mergeClasses(styles.note, styles.dialogTouch)}
            onDetails={() => setDamageDetails(true)}
            onDismiss={() => {
              setDamageShown(false);
              ipc.dismissDamageBanner().catch(() => {});
            }}
            onGoneWithFocus={() => page.current?.focus()}
          />
        )}
        <DamagedDetails
          ipc={ipc}
          copy={PHONE_DAMAGED_COPY}
          surfaceClassName={styles.dialogTouch}
          open={damageDetails}
          onClose={closeDamageDetails}
        />
        {section === "meetings" ? (
          open === null ? (
            <MeetingsPage timer={timer} now={now} onOpen={setOpen} recovered={recovered} />
          ) : (
            <PhoneMeeting
              item={open}
              tab={tab}
              onTab={setTab}
              onBack={() => setOpen(null)}
              backFirst={backFirst}
              timer={timer}
            />
          )
        ) : section === "record" ? (
          <RecordPage recording={recording} />
        ) : noticesOpen ? (
          <NoticesPage onBack={() => setNoticesOpen(false)} />
        ) : (
          <SettingsPage timer={timer} onNotices={() => setNoticesOpen(true)} />
        )}
      </main>
      <nav aria-label="Sections" className={styles.tabs}>
        <TabButton label="Meetings" icon={<MeetingsIcon />} selected={section === "meetings"} onPress={() => choose("meetings")} />
        <CentreRecordButton
          selected={section === "record"}
          onPress={() => {
            // Record starts a recording unless one is on (decided, T10.4h: Record is the only
            // way into the screen, and the screen offers Stop at once, even while starting);
            // either way it opens the screen.
            recording.start();
            choose("record");
          }}
        />
        <TabButton label="Settings" icon={<SettingsIcon />} selected={section === "settings"} onPress={() => choose("settings")} />
      </nav>
    </div>
  );
}

function TabButton({
  label,
  icon,
  selected,
  onPress,
}: {
  label: string;
  icon: ReactNode;
  selected: boolean;
  onPress(): void;
}) {
  const styles = useStyles();
  return (
    <button
      type="button"
      className={mergeClasses(styles.tabButton, selected && styles.tabSelected)}
      aria-current={selected ? "page" : undefined}
      onClick={onPress}
    >
      {icon}
      <span>{label}</span>
    </button>
  );
}

/** Record as a round button raised above the bar: the whole column is the touch target, the
 * circle alone 64 px, and a tap on the raised part reaches the button. */
function CentreRecordButton({ selected, onPress }: { selected: boolean; onPress(): void }) {
  const styles = useStyles();
  return (
    <button
      type="button"
      data-centre="true"
      className={mergeClasses(styles.tabButton, styles.centreButton, selected && styles.tabSelected)}
      aria-current={selected ? "page" : undefined}
      onClick={onPress}
    >
      <span data-centre-circle className={mergeClasses(styles.centreCircle, selected && styles.centreCircleSelected)}>
        <RecordIcon />
      </span>
      <span>Record</span>
    </button>
  );
}

type ListLoad = { status: "loading" } | { status: "failed"; error: string } | { status: "loaded"; meetings: MeetingListItem[] };

/** The recordings start-up recovery saved whose notice still shows (T10.4n), for the shell's
 * life: read when the shell mounts (again after a failed read, when the list next loads), each
 * shown on the meeting list until dismissed. Rust keeps a notice until `drawn` reports it (once
 * per meeting), so one the screen never drew (the app closed or the page reloaded first) shows
 * at the next start, and one it drew never again. */
type PhoneRecovered = {
  /** The notices still shown, the first on top. */
  notices: RecoveredRecording[];
  /** The meeting list loaded: reads the notices again if the last read failed. */
  listLoaded(): void;
  /** The list has drawn `meeting`'s notice. */
  drawn(meeting: string): void;
  /** The notice of `meeting` is closed (Dismiss, or Open meeting). */
  dismiss(meeting: string): void;
};

function usePhoneRecovered(): PhoneRecovered {
  const ipc = usePhoneIpc();
  const [notices, setNotices] = useState<RecoveredRecording[]>([]);
  const reported = useRef(new Set<string>());
  // Whether the last read failed (the store still opening past its wait, say): the notices
  // stay stored, and the next successful list load reads them again.
  const readFailed = useRef(false);
  // Whether the list has loaded in this shell's life, and whether the read now running is the
  // one immediate retry of a failed read.
  const listSeen = useRef(false);
  const retrying = useRef(false);
  const [attempt, setAttempt] = useState(0);
  useEffect(() => {
    let live = true;
    readFailed.current = false;
    const isRetry = retrying.current;
    retrying.current = false;
    ipc.phoneRecoveredRecordings().then(
      (r) => {
        if (live && r.length > 0) setNotices(r);
      },
      () => {
        if (!live) return;
        readFailed.current = true;
        // A read that fails after the list has loaded is retried once at once, since no list
        // load may follow; a retry that fails too waits for the next list load.
        if (listSeen.current && !isRetry) {
          retrying.current = true;
          setAttempt((n) => n + 1);
        }
      },
    );
    return () => {
      live = false;
    };
  }, [ipc, attempt]);
  const listLoaded = useCallback(() => {
    listSeen.current = true;
    if (readFailed.current) setAttempt((n) => n + 1);
  }, []);
  const drawn = useCallback(
    (meeting: string) => {
      if (reported.current.has(meeting)) return;
      reported.current.add(meeting);
      // A refused report leaves the notice stored: it shows again at the next start.
      ipc.phoneRecoveredSeen(meeting).catch(() => {});
    },
    [ipc],
  );
  const dismiss = useCallback((meeting: string) => setNotices((all) => all.filter((n) => n.meeting !== meeting)), []);
  return { notices, listLoaded, drawn, dismiss };
}

/** The recovery notice on the meeting list (T10.4n): the desktop's words and buttons. It tells
 * Rust it was drawn once it is on the screen and the page is visible (mounted while the app is
 * in the background, it waits for the page to show); Open meeting shows only while the list
 * holds the meeting. */
function RecoveredBar({
  notice,
  item,
  onDrawn,
  onOpen,
  onDismiss,
}: {
  notice: RecoveredRecording;
  item: MeetingListItem | undefined;
  onDrawn(meeting: string): void;
  onOpen(m: MeetingListItem): void;
  onDismiss(meeting: string): void;
}) {
  const styles = useStyles();
  useEffect(() => {
    if (document.visibilityState === "visible") {
      onDrawn(notice.meeting);
      return;
    }
    const shown = () => {
      if (document.visibilityState !== "visible") return;
      document.removeEventListener("visibilitychange", shown);
      onDrawn(notice.meeting);
    };
    document.addEventListener("visibilitychange", shown);
    return () => document.removeEventListener("visibilitychange", shown);
  }, [notice.meeting, onDrawn]);
  return (
    <MessageBar intent="info" layout="multiline" className={styles.note}>
      <MessageBarBody>
        <MessageBarTitle>{RECOVERED_TITLE}</MessageBarTitle>
        {recoveredText(notice.saved_ms)}
      </MessageBarBody>
      <MessageBarActions>
        {item !== undefined && (
          <Button
            className={styles.touch}
            onClick={() => {
              onDismiss(notice.meeting);
              onOpen(item);
            }}
          >
            Open meeting
          </Button>
        )}
        <Button className={styles.touch} appearance="transparent" onClick={() => onDismiss(notice.meeting)}>
          Dismiss
        </Button>
      </MessageBarActions>
    </MessageBar>
  );
}

function MeetingsPage({
  timer,
  now,
  onOpen,
  recovered,
}: {
  timer: Timer;
  now: () => number;
  onOpen(m: MeetingListItem): void;
  recovered: PhoneRecovered;
}) {
  const styles = useStyles();
  const ipc = usePhoneIpc();
  // The day the groups are relative to, moving at midnight while the list is open.
  const today = useLocalDay(timer, now);
  const [load, setLoad] = useState<ListLoad>({ status: "loading" });
  const [attempt, setAttempt] = useState(0);
  // Every read of the list is numbered, the first load included, and only the latest is applied
  // (T10.8e): an older answer never replaces a newer one. What sync brought is read again
  // without a spinner; a failed read then keeps what is shown.
  const listReads = useRef(0);
  useSyncEvents(() => {
    const n = ++listReads.current;
    ipc.listMeetings().then(
      (view) => n === listReads.current && setLoad({ status: "loaded", meetings: view.meetings }),
      () => {},
    );
  });
  useEffect(() => {
    let live = true;
    const n = ++listReads.current;
    setLoad({ status: "loading" });
    ipc.listMeetings().then(
      (view) => live && n === listReads.current && setLoad({ status: "loaded", meetings: view.meetings }),
      (e: unknown) => live && n === listReads.current && setLoad({ status: "failed", error: errorText(e) }),
    );
    return () => {
      live = false;
    };
  }, [ipc, attempt]);
  const notice = recovered.notices[0];
  const { listLoaded } = recovered;
  useEffect(() => {
    if (load.status === "loaded") listLoaded();
  }, [load.status, listLoaded]);

  return (
    <>
      <h1 className={styles.heading}>
        <Title2>Meetings</Title2>
      </h1>
      {notice !== undefined && (
        <RecoveredBar
          notice={notice}
          item={load.status === "loaded" ? load.meetings.find((m) => m.id === notice.meeting) : undefined}
          onDrawn={recovered.drawn}
          onOpen={onOpen}
          onDismiss={recovered.dismiss}
        />
      )}
      {load.status === "loading" && <Spinner label="Loading meetings" />}
      {load.status === "failed" && (
        <MessageBar intent="error" layout="multiline">
          <MessageBarBody>{load.error}</MessageBarBody>
          <MessageBarActions>
            <Button className={styles.touch} onClick={() => setAttempt((n) => n + 1)}>
              Try again
            </Button>
          </MessageBarActions>
        </MessageBar>
      )}
      {load.status === "loaded" && load.meetings.length === 0 && <Body1 className={styles.muted}>{NO_MEETINGS}</Body1>}
      {load.status === "loaded" &&
        groupByDay(load.meetings, today).map((g) => (
          <section key={g.key} className={styles.group} aria-labelledby={`group-${g.key}`}>
            <Subtitle2 as="h2" id={`group-${g.key}`} className={styles.groupHeading}>
              {g.label}
            </Subtitle2>
            <ul className={styles.list} aria-label={g.label}>
              {g.meetings.map((m) => (
                <li key={m.id}>
                  <button type="button" className={styles.row} data-meeting={m.id} onClick={() => onOpen(m)}>
                    <Body1Strong className={styles.rowTitle}>{displayTitle(m)}</Body1Strong>{" "}
                    <Caption1 className={styles.rowLine}>{phoneLine(m, DAY_GROUPS.has(g.key))}</Caption1>
                  </button>
                </li>
              ))}
            </ul>
          </section>
        ))}
    </>
  );
}

type Tab = "summary" | "transcript" | "speakers";

/** A meeting's Summary and Transcript, read-only (T10.2b2). */
function PhoneMeeting({
  item,
  tab,
  onTab,
  onBack,
  backFirst,
  timer,
}: {
  item: MeetingListItem;
  tab: Tab;
  onTab(t: Tab): void;
  onBack(): void;
  /** Set to what Back closes first while this page shows something above it. */
  backFirst?: MutableRefObject<(() => boolean) | null>;
  /** The clock a finish's progress is asked on (T10.4m). */
  timer: Timer;
}) {
  const styles = useStyles();
  const ipc = usePhoneIpc();
  const [detail, setDetail] = useState<MeetingDetail | null>(null);
  const [error, setError] = useState<string | null>(null);
  const setTab = onTab;
  const [cited, setCited] = useState<string | null>(null);
  const [attempt, setAttempt] = useState(0);
  const rows = useRef(new Map<string, HTMLDivElement>());
  // Read again after a speaker change; a failure is the caller's to show (the change itself was
  // made).
  // Every read of the meeting is numbered (the first, Try again, a reload and a sync read) and
  // only the latest is applied (T10.8e): an older answer never replaces a newer one.
  const detailReads = useRef(0);
  const reload = useCallback(async () => {
    const n = ++detailReads.current;
    const d = await ipc.getMeeting(item.id);
    if (n === detailReads.current) setDetail(d);
  }, [ipc, item.id]);
  // A finish ended (T10.4m): read the meeting again; a failed read says so with Try again.
  const finished = useCallback(() => {
    reload().catch((e: unknown) => setError(errorText(e)));
  }, [reload]);
  // Sync changed this meeting or a person (T10.8e): read it again quietly; a meeting deleted on
  // another device goes back to the list with no error, as the desktop shows none.
  useSyncEvents((e) => {
    if (!e.people && !e.meetings.includes(item.id)) return;
    reload().catch((err: unknown) => {
      if (err instanceof IpcFailure && err.error.kind === "meeting_not_found") onBack();
    });
  });
  useEffect(() => {
    let live = true;
    const n = ++detailReads.current;
    setError(null);
    ipc.getMeeting(item.id).then(
      (d) => live && n === detailReads.current && setDetail(d),
      (e: unknown) => live && n === detailReads.current && setError(errorText(e)),
    );
    return () => {
      live = false;
    };
  }, [ipc, item.id, attempt]);
  // A citation shows its line; any other tab change opens at the top.
  const top = useRef<HTMLDivElement | null>(null);
  useEffect(() => {
    const row = tab === "transcript" && cited !== null ? rows.current.get(cited) : undefined;
    if (row !== undefined) return scrollLineIntoView(row);
    top.current?.scrollIntoView?.({ block: "start" });
  }, [tab, cited]);
  const rowRef = useCallback((segment: string, el: HTMLDivElement | null) => {
    if (el === null) rows.current.delete(segment);
    else rows.current.set(segment, el);
  }, []);
  const openCitation = (c: Citation) => {
    setCited(c.segment_id);
    setTab("transcript");
  };
  // Export (T10.5c). A share sheet opened says nothing more; a note written says where.
  const [exportNotice, setExportNotice] = useState<{ intent: "success" | "warning"; text: string } | null>(null);
  const [exporting, setExporting] = useState(false);
  // Set at once on a tap, before any read, so a second tap cannot start a second run (state
  // would be read from the render the tap came from).
  const running = useRef(false);
  const [askingReexport, setAskingReexport] = useState(false);
  // Back closes the question first.
  useEffect(() => {
    if (backFirst === undefined || !askingReexport) return;
    backFirst.current = () => {
      setAskingReexport(false);
      return true;
    };
    return () => {
      backFirst.current = null;
    };
  }, [backFirst, askingReexport]);
  // This page exported the meeting to a folder since its detail was read (T14.63).
  const [exportedHere, setExportedHere] = useState(false);
  // Whether this phone's order chooses any writer (T10.9b): read once with the page, the order
  // alone (no relay request); unknown until read, and while unknown nothing is said.
  const [noWriter, setNoWriter] = useState(false);
  useEffect(() => {
    let live = true;
    ipc.phoneSummaries(false).then(
      (v) => live && setNoWriter(v.steps.length === 0),
      () => {},
    );
    return () => {
      live = false;
    };
  }, [ipc]);
  // The waiting banner's Stop (T10.9b, the desktop's): stopped, the meeting is read again (its
  // run note says so); otherwise the reason nothing was stopped.
  const [stopNotice, setStopNotice] = useState<{ intent: "info" | "error"; text: string } | null>(null);
  const stopping = useRef(false);
  const stopWaiting = async () => {
    if (stopping.current) return;
    stopping.current = true;
    setStopNotice(null);
    try {
      const why = await ipc.stopWaitingSummary(item.id);
      if (why !== null) setStopNotice({ intent: "info", text: why });
      await reload();
    } catch {
      setStopNotice({ intent: "error", text: ORDER_COPY.stop.failed });
    } finally {
      stopping.current = false;
    }
  };
  const runExport = async () => {
    running.current = true;
    setExporting(true);
    setExportNotice(null);
    try {
      const done = await ipc.exportPhoneMeeting(item.id);
      if (done.note_path !== null) {
        setExportedHere(true);
        setExportNotice({ intent: "success", text: exportedText(done.note_path) });
      }
    } catch (e) {
      setExportNotice({ intent: "warning", text: errorText(e) });
    } finally {
      running.current = false;
      setExporting(false);
    }
  };
  // T14.63: exporting again replaces the whole note, so a meeting exported before asks first,
  // but only when the note goes to a folder: a share replaces nothing. A folder read that fails
  // asks (the safe way round).
  const onExport = async () => {
    if (running.current) return;
    if (!((detail?.exported ?? false) || exportedHere)) return void runExport();
    running.current = true;
    let toFolder = true;
    try {
      toFolder = (await ipc.phoneVault()).name !== null;
    } catch {
      // Asks.
    }
    running.current = false;
    if (toFolder) setAskingReexport(true);
    else void runExport();
  };
  return (
    <>
      <div className={styles.meetingTop} ref={top}>
        <Button appearance="subtle" className={styles.back} aria-label="Back to meetings" icon={<BackIcon />} onClick={onBack}>
          Meetings
        </Button>
        <h1 className={styles.heading}>
          <Title2>{displayTitle(item)}</Title2>
        </h1>
        {detail !== null && <Caption1 className={styles.muted}>{headerLine(detail)}</Caption1>}
        {detail !== null && (
          <div className={styles.buttons}>
            {/* Focusable while off, so focus stays on it during a run (a plain `disabled` blurs it). */}
            <Button className={styles.touchButton} disabledFocusable={exporting} onClick={() => void onExport()}>
              {PHONE_EXPORT}
            </Button>
          </div>
        )}
        {/* A meeting that records is never finishing, whatever an older read says. */}
        {detail !== null && detail.state !== "Recording" && (
          <PhoneFinish
            meeting={item.id}
            // Never another device's meeting: its recording is that device's (T10.8h).
            offered={detail.state === "Unprocessed" && detail.audio_kept && !detail.recorded_elsewhere}
            timer={timer}
            onFinished={finished}
          />
        )}
        <ReexportQuestion
          open={askingReexport}
          onExport={() => void runExport()}
          onClose={() => setAskingReexport(false)}
          surfaceClassName={styles.dialogTouch}
        />
        <TabList
          selectedValue={tab}
          onTabSelect={(_, d) => {
            // A tab picked by hand opens at the top: the last citation no longer applies.
            setCited(null);
            setTab(d.value as Tab);
          }}
        >
          <Tab value="summary" className={styles.tab}>
            Summary
          </Tab>
          <Tab value="transcript" className={styles.tab}>
            Transcript
          </Tab>
          <Tab value="speakers" className={styles.tab}>
            Speakers
          </Tab>
        </TabList>
      </div>
      {error !== null && (
        <MessageBar intent="error" layout="multiline">
          <MessageBarBody>{error}</MessageBarBody>
          <MessageBarActions>
            <Button className={styles.touch} onClick={() => setAttempt((n) => n + 1)}>
              Try again
            </Button>
          </MessageBarActions>
        </MessageBar>
      )}
      {exportNotice !== null && (
        <MessageBar intent={exportNotice.intent} layout="multiline" className={styles.note}>
          <MessageBarBody>{exportNotice.text}</MessageBarBody>
        </MessageBar>
      )}
      {/* The one banner for a summary written on another computer, on every tab (the desktop's). */}
      {detail?.waiting_for != null && (
        <MessageBar intent="info" role="status" layout="multiline" className={styles.note}>
          <MessageBarBody>
            <MessageBarTitle>{WAITING_TITLE}</MessageBarTitle>
            {detail.waiting_for}
          </MessageBarBody>
          <MessageBarActions>
            <Button
              className={styles.touch}
              aria-label={fillCopy(ORDER_COPY.stop.label, { device: detail.waiting_device ?? ORDER_COPY.unnamed })}
              onClick={() => void stopWaiting()}
            >
              {ORDER_COPY.stop.button}
            </Button>
          </MessageBarActions>
        </MessageBar>
      )}
      {stopNotice !== null && (
        <MessageBar intent={stopNotice.intent} layout="multiline" className={styles.note}>
          <MessageBarBody>{stopNotice.text}</MessageBarBody>
        </MessageBar>
      )}
      {detail === null && error === null && <Spinner label="Loading the meeting" />}
      {detail !== null && (
        <div className={styles.meetingBody}>
          {tab === "summary" ? (
            <>
              <PhoneSummaryNotes detail={detail} noWriter={noWriter} />
              <ReadOnlySummary detail={detail} onCite={openCitation} />
            </>
          ) : tab === "transcript" ? (
            <ReadOnlyTranscript detail={detail} cited={cited} rowRef={rowRef} />
          ) : (
            <PhoneSpeakers detail={detail} state={item.state} onChanged={reload} />
          )}
        </div>
      )}
    </>
  );
}

/** Finish on a meeting's page (T10.4m), never drawn while the meeting records. `offered`: the
 * meeting's cleanup did not complete (it reads Unprocessed) and its recording is on this phone.
 * Whether a cleanup runs on it is asked when the page opens, then every `FINISHING_POLL_MS`
 * while one runs; when it ends, `onFinished` reads the meeting again. How the last finish went
 * shows whenever nothing runs, offered or not (a left pass reads Processing), and its note
 * always; the button only when offered. */
function PhoneFinish({
  meeting,
  offered,
  timer,
  onFinished,
}: {
  meeting: string;
  offered: boolean;
  timer: Timer;
  onFinished(): void;
}) {
  const styles = useStyles();
  const ipc = usePhoneIpc();
  const [view, setView] = useState<PhoneFinishView | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [starting, setStarting] = useState(false);
  // Set at once on a tap, so a second tap cannot start a second request.
  const running = useRef(false);
  const live = useRef(true);
  const ask = useCallback(() => {
    ipc.phoneMeetingFinish(meeting).then(
      (v) => {
        if (live.current) setView(v);
      },
      // The next look asks again; a look has nothing to show.
      () => {},
    );
  }, [ipc, meeting]);
  useEffect(() => {
    live.current = true;
    ask();
    return () => {
      live.current = false;
    };
  }, [ask]);
  const finishing = view?.finishing ?? false;
  useEffect(() => {
    if (finishing) return timer.setInterval(ask, FINISHING_POLL_MS);
  }, [finishing, timer, ask]);
  // The end of a cleanup this page saw running.
  const wasFinishing = useRef(false);
  useEffect(() => {
    if (wasFinishing.current && !finishing) onFinished();
    wasFinishing.current = finishing;
  }, [finishing, onFinished]);
  const finish = async () => {
    if (running.current) return;
    running.current = true;
    setStarting(true);
    setError(null);
    try {
      const v = await ipc.finishPhoneMeeting(meeting);
      if (live.current) setView(v);
    } catch (e) {
      if (live.current) setError(errorText(e));
    } finally {
      running.current = false;
      if (live.current) setStarting(false);
    }
  };
  const note = view?.note ?? null;
  const problem = finishing ? null : (view?.problem ?? null);
  if (!finishing && !offered && note === null && problem === null) return null;
  return (
    <div className={styles.finish}>
      {note !== null && (
        <MessageBar intent="warning" layout="multiline">
          <MessageBarBody>{note}</MessageBarBody>
        </MessageBar>
      )}
      {problem !== null && (
        <MessageBar intent="warning" layout="multiline">
          <MessageBarBody>{problem}</MessageBarBody>
        </MessageBar>
      )}
      {finishing ? (
        <div role="status">
          <Spinner size="tiny" labelPosition="after" label={PHONE_FINISHING} />
        </div>
      ) : (
        offered && (
          <>
            {error !== null && (
              <MessageBar intent="error" layout="multiline">
                <MessageBarBody>{error}</MessageBarBody>
              </MessageBar>
            )}
            <Body1>{PHONE_FINISH_INTRO}</Body1>
            {/* Focusable while off, so focus stays on it while the request runs. */}
            <Button className={styles.touchButton} disabledFocusable={starting} onClick={() => void finish()}>
              {PHONE_FINISH}
            </Button>
          </>
        )
      )}
    </div>
  );
}

/** What a speaker change said: the voice sample copy on success, the refusal on failure. */
type SpeakerNotice = { intent: "success" | "info" | "error"; title?: string; text: string };

/** The meeting's Speakers as a page of its own (T10.2c): the desktop's Speakers panel over the
 * phone's commands. Play reads the voice's clip from the meeting's own recording on this phone;
 * Save is the per-voice consent, as on the desktop. "This is me", merging two voices and Manage
 * people stay desktop-only, so a name here always links (or saves). */
function PhoneSpeakers({
  detail,
  state,
  onChanged,
}: {
  detail: MeetingDetail;
  state: MeetingListItem["state"];
  onChanged(): Promise<void>;
}) {
  const styles = useStyles();
  const ipc = usePhoneIpc();
  const [persons, setPersons] = useState<PersonItem[]>([]);
  const [notice, setNotice] = useState<SpeakerNotice | null>(null);
  const readPersons = useCallback(async () => {
    setPersons((await ipc.listPersons()).persons);
  }, [ipc]);
  // A read that failed says so with the read's own refusal: the cards and the name list may be
  // out of date until the next read.
  const readFailed = (e: unknown) => setNotice({ intent: "error", text: errorText(e) });
  useEffect(() => {
    readPersons().catch(readFailed);
  }, [readPersons]);
  const sample = useSamplePlayer(
    (speaker) => ipc.speakerSample(detail.id, speaker),
    (e) => setNotice({ intent: "error", title: "The sample could not be played", text: errorText(e) }),
  );
  /** Runs a change and reads the meeting and the persons again; false when it was refused. */
  const run = async (f: () => Promise<SpeakerNotice | null>, failTitle: string): Promise<boolean> => {
    let said: SpeakerNotice | null;
    try {
      said = await f();
    } catch (e) {
      setNotice({ intent: "error", title: failTitle, text: errorText(e) });
      return false;
    }
    setNotice(said);
    try {
      await Promise.all([onChanged(), readPersons()]);
    } catch (e) {
      readFailed(e);
    }
    return true;
  };
  // The desktop locks edits while the meeting finishes (its final pass may change who is who)
  // and "Not <name>" while it records or finishes. The phone has no finishing signal yet: it locks
  // both while the list said the meeting records or waits for or runs its work after recording,
  // as read when the meeting was opened. T10.4 must wire the finishing signal, as the desktop's.
  // Interrupted and Unprocessed meetings are settled, as on the desktop, and stay editable. A
  // meeting not finished on another device is locked as on the desktop (T10.8h).
  const locked =
    state === "Recording" || state === "Processing" || state === "Waiting" || state === "UnfinishedElsewhere";
  const success = (text: string | null): SpeakerNotice | null => (text === null ? null : { intent: "success", text });
  return (
    <div className={styles.speakers}>
      {notice !== null && (
        <MessageBar intent={notice.intent} layout="multiline" className={styles.note}>
          <MessageBarBody>
            {notice.title !== undefined && <strong>{notice.title}. </strong>}
            {notice.text}
          </MessageBarBody>
        </MessageBar>
      )}
      <SpeakersPanel
        id={`speakers-${detail.id}`}
        detail={detail}
        persons={persons}
        noAudio={sample.noAudio}
        locked={locked}
        lockedNote={state === "UnfinishedElsewhere" ? UNFINISHED_ELSEWHERE_COPY.page : undefined}
        linesLocked={locked}
        onPlay={(s) => void sample.play(s)}
        onLink={(s, choice: LinkChoice) =>
          run(async () => {
            const was = personNameOf(detail, s);
            const result = await ipc.linkSpeaker(detail.id, s, choice);
            return success(linkedText(was, choiceName(choice, persons), result));
          }, "The speaker was not linked")
        }
        // Save voice (T10.4): the phone runs the final pass of the meetings it records, which is
        // what stores a voice; the desktop's words for the result.
        onSave={(s, choice, name) =>
          run(async () => {
            const was = personNameOf(detail, s);
            const saved = await ipc.saveVoice(detail.id, s, choice);
            return { intent: voiceKept(saved.outcome) ? "success" : "info", text: savedVoiceText(was, name, saved) };
          }, "The voice was not saved")
        }
        onIgnore={(s) =>
          run(async () => {
            await ipc.ignoreSpeaker(detail.id, s);
            return null;
          }, "The voice was not ignored")
        }
        onUnignore={(s) =>
          run(async () => {
            await ipc.unignoreSpeaker(detail.id, s);
            return null;
          }, "The voice was not changed")
        }
        onNotThisPerson={(s) =>
          run(async () => {
            const was = personNameOf(detail, s) ?? "";
            return success(notThisPersonText(was, await ipc.notThisPerson(detail.id, s)));
          }, "The voice was not changed")
        }
      />
      {/* The play-sample audio (blob: URL, CSP media-src blob:). */}
      <audio ref={sample.audioRef} hidden />
    </div>
  );
}

/** The notes above the summary that apply on the phone, in its own words (T10.2d): out of
 * date (no Re-summarise here), kept on the user's computers (no writer to allow here; not
 * while another computer writes the summary, as on the desktop), the last run's account (the
 * desktop's run note, in the phone's words, T10.9b) and, for a meeting this phone recorded with
 * no summary and no run while its order chooses no writer, where to choose one (T10.9b). */
function PhoneSummaryNotes({ detail, noWriter }: { detail: MeetingDetail; noWriter: boolean }) {
  const styles = useStyles();
  const nothingChosen =
    noWriter &&
    detail.summary === null &&
    detail.waiting_for === null &&
    detail.summary_run === null &&
    !detail.recorded_elsewhere &&
    detail.state !== "Recording";
  return (
    <>
      {detail.summary_run !== null && detail.waiting_for === null && (
        <MessageBar intent="info" role="status" layout="multiline" className={styles.note}>
          <MessageBarBody>{detail.summary_run}</MessageBarBody>
        </MessageBar>
      )}
      {nothingChosen && <Body1>{ORDER_COPY.phone.no_writer}</Body1>}
      {detail.summary_stale && (
        <MessageBar intent="warning" layout="multiline" className={styles.note}>
          <MessageBarBody>{detail.summary_stale_names ? PHONE_STALE_NAMES : PHONE_STALE_TRANSCRIPT}</MessageBarBody>
        </MessageBar>
      )}
      {detail.kept_local !== null && detail.waiting_for === null && (
        <MessageBar intent="info" layout="multiline" className={styles.note}>
          <MessageBarBody>
            <strong>{PHONE_KEPT_LOCAL_LEAD}</strong>
            {PHONE_KEPT_LOCAL.slice(PHONE_KEPT_LOCAL_LEAD.length)}
          </MessageBarBody>
        </MessageBar>
      )}
    </>
  );
}

/** What the phone shows when a screen throws while rendering: the app's fixed words and Reload
 * (`CrashScreen`), never the error. Not `RootErrorBoundary`, which asks the desktop's commands
 * about a recording; the phone records nothing yet. */
export class PhoneErrorBoundary extends Component<{ children: ReactNode; onReload?: () => void }, { failed: boolean }> {
  state = { failed: false };

  static getDerivedStateFromError() {
    // Only that it failed: the error is not read or kept.
    return { failed: true };
  }

  render() {
    if (!this.state.failed) return this.props.children;
    return (
      <CrashScreen
        recording={false}
        stop="idle"
        stopped={false}
        onStop={() => {}}
        onReload={() => (this.props.onReload ? this.props.onReload() : window.location.reload())}
      />
    );
  }
}

/** Whether a recording is on (starting, recording or stopping). */
function recordingOn(state: PhoneRecordingState | null): boolean {
  return state === "starting" || state === "recording" || state === "stopping";
}

/** What the screen's meter shows: the time heard, the level and the voice dot. */
type MeterReading = { elapsedMs: number; level: number | null; speaking: boolean };

const NO_READING: MeterReading = { elapsedMs: 0, level: null, speaking: false };

/** The meter's readings, kept apart from the shell's state so a poll renders only the meter's
 * leaves (the desktop's `createLevels`, T9.24): the shell renders only when the recording's state
 * or problem changes, never per poll. */
type RecordingMeter = {
  get(): MeterReading;
  set(r: MeterReading): void;
  subscribe(listener: () => void): () => void;
};

function createRecordingMeter(): RecordingMeter {
  let current = NO_READING;
  const listeners = new Set<() => void>();
  return {
    get: () => current,
    set(r) {
      if (r.elapsedMs === current.elapsedMs && r.level === current.level && r.speaking === current.speaking) return;
      current = r;
      for (const l of [...listeners]) l();
    },
    subscribe(listener) {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
  };
}

/** The meter's latest reading; renders the caller only when it changes. */
function useMeterReading(meter: RecordingMeter): MeterReading {
  return useSyncExternalStore(meter.subscribe, meter.get, meter.get);
}

/** The recording's state and why it ended, the part of an answer the shell renders. */
/** The view's state, fixed copy and whether a meeting's cleanup runs. */
type RecordingStatus = {
  state: PhoneRecordingState;
  problem: string | null;
  note: string | null;
  noteId: number | null;
  noteRecordedMs: number | null;
  finishing: boolean;
};

/** The line beside a cleanup's note naming its meeting, so it never reads as another's (T10.4). */
export function noteMeetingLine(recordedMs: number): string {
  return `Meeting recorded at ${clockTime(recordedMs)}`;
}

type PhoneRecording = {
  /** What Rust last said, `null` until the first answer. */
  status: RecordingStatus | null;
  /** The time heard, the level and the voice dot. */
  meter: RecordingMeter;
  /** Why the last start or stop was refused, in the app's words. */
  error: string | null;
  /** Starts a recording unless one is on. */
  start(): void;
  /** Stop, while recording or while starting (a start still waiting for the person is given up). */
  stop(): void;
};

const STARTING: PhoneRecordingView = {
  state: "starting",
  elapsed_ms: 0,
  level_dbfs: null,
  speaking: false,
  problem: null,
  note: null,
  note_id: null,
  note_recorded_ms: null,
  finishing: false,
};

/** The recording screen's state, held by the shell so a recording goes on while another tab is
 * open: asked once at the start (a recording that outlived a reload shows again), then every
 * `RECORD_POLL_MS` while one is on, a tick skipped while a poll is still unanswered. Its rules:
 * - an answer is applied only when no request sent after it has been applied (`applied`), so a
 *   slow answer never takes the screen back;
 * - while a start is unsettled, an answer saying idle or ended is not applied (it can only be
 *   Rust's state from before the start, and showing it would leave the mic live under an idle
 *   screen); a start that answered but whose answer was not applied asks once more;
 * - Stop settles the start: the start still waiting is Rust's to drop. */
function usePhoneRecording(timer: Timer): PhoneRecording {
  const ipc = usePhoneIpc();
  const [meter] = useState(createRecordingMeter);
  const [status, setStatus] = useState<RecordingStatus | null>(null);
  const [error, setError] = useState<string | null>(null);
  const sent = useRef(0);
  const applied = useRef(0);
  const live = useRef(true);
  const statusRef = useRef<RecordingStatus | null>(null);
  const startUnsettled = useRef(false);
  const pollInFlight = useRef(false);
  const apply = useCallback(
    (n: number, v: PhoneRecordingView): boolean => {
      if (!live.current || n <= applied.current) return false;
      if (startUnsettled.current && (v.state === "idle" || v.state === "ended")) return false;
      applied.current = n;
      meter.set({ elapsedMs: v.elapsed_ms, level: v.level_dbfs, speaking: v.speaking });
      const was = statusRef.current;
      if (
        was === null ||
        was.state !== v.state ||
        was.problem !== v.problem ||
        was.note !== v.note ||
        was.noteId !== v.note_id ||
        was.noteRecordedMs !== v.note_recorded_ms ||
        was.finishing !== v.finishing
      ) {
        const next = {
          state: v.state,
          problem: v.problem,
          note: v.note,
          noteId: v.note_id,
          noteRecordedMs: v.note_recorded_ms,
          finishing: v.finishing,
        };
        statusRef.current = next;
        setStatus(next);
      }
      return true;
    },
    [meter],
  );
  const poll = useCallback(() => {
    if (pollInFlight.current) return;
    pollInFlight.current = true;
    const n = ++sent.current;
    ipc.phoneRecording().then(
      (v) => {
        pollInFlight.current = false;
        apply(n, v);
      },
      () => {
        pollInFlight.current = false;
      },
    );
  }, [ipc, apply]);
  useEffect(() => {
    live.current = true;
    poll();
    return () => {
      live.current = false;
    };
  }, [poll]);
  const on = recordingOn(status?.state ?? null);
  const finishing = status?.finishing ?? false;
  useEffect(() => {
    if (on) return timer.setInterval(poll, RECORD_POLL_MS);
    // A meeting's cleanup runs: ask now and then, so its note shows.
    if (finishing) return timer.setInterval(poll, FINISHING_POLL_MS);
  }, [on, finishing, timer, poll]);
  const refused = useCallback(
    (e: unknown) => {
      if (!live.current) return;
      setError(errorText(e));
      // What Rust holds after a refusal comes with the next answer.
      poll();
    },
    [poll],
  );
  const start = useCallback(() => {
    if (recordingOn(statusRef.current?.state ?? null)) return;
    setError(null);
    startUnsettled.current = true;
    apply(++sent.current, STARTING);
    const n = ++sent.current;
    ipc.startPhoneRecording().then(
      (v) => {
        const unsettled = startUnsettled.current;
        startUnsettled.current = false;
        if (!apply(n, v) && unsettled) poll();
      },
      (e: unknown) => {
        startUnsettled.current = false;
        refused(e);
      },
    );
  }, [apply, ipc, poll, refused]);
  const stop = useCallback(() => {
    startUnsettled.current = false;
    setError(null);
    const n = ++sent.current;
    ipc.stopPhoneRecording().then((v) => apply(n, v), refused);
  }, [apply, ipc, refused]);
  return { status, meter, error, start, stop };
}

/** The time heard: the only part of the screen besides the level a poll renders. */
function RecordingClock({ meter, className }: { meter: RecordingMeter; className: string }) {
  const { elapsedMs } = useMeterReading(meter);
  return (
    <Subtitle2 className={className} aria-label="Elapsed">
      {clock(elapsedMs)}
    </Subtitle2>
  );
}

/** The level bar and the voice dot ("You", the desktop meeting screen's meter). */
function RecordingLevel({ meter }: { meter: RecordingMeter }) {
  const styles = useStyles();
  const { level, speaking } = useMeterReading(meter);
  return (
    <>
      <ProgressBar aria-label="You level" value={meterValue(level)} max={1} thickness="large" />
      <span
        role="img"
        aria-label={speaking ? "You speaking" : "You quiet"}
        className={mergeClasses(styles.voiceDot, speaking && styles.voiceDotOn)}
      />
    </>
  );
}

/** A note about a meeting, drawn on the Record screen: a cleanup's note names its meeting and is
 * acknowledged once drawn (only this screen does, so a poll from another tab never hides it). */
function RecordingNote({ text, id, recordedMs }: { text: string; id: number | null; recordedMs: number | null }) {
  const styles = useStyles();
  const ipc = usePhoneIpc();
  useEffect(() => {
    if (id !== null) ipc.phoneRecordingNoteSeen(id).catch(() => {});
  }, [ipc, id]);
  return (
    <MessageBar intent="warning" layout="multiline" className={styles.note}>
      <MessageBarBody>
        {text}
        {recordedMs !== null && (
          <>
            {" "}
            <Caption1>{noteMeetingLine(recordedMs)}</Caption1>
          </>
        )}
      </MessageBarBody>
    </MessageBar>
  );
}

/** The recording screen (T10.4h): while a recording is on, "Listening", the time heard, the mic's
 * level and voice dot (the desktop meeting screen's words), and Stop, also while it starts;
 * afterwards what happened and Record again. */
function RecordPage({ recording }: { recording: PhoneRecording }) {
  const styles = useStyles();
  const { status, meter, error } = recording;
  const state = status?.state ?? "idle";
  const on = state === "recording" || state === "stopping";
  return (
    <>
      <h1 className={styles.heading}>
        <Title2>Record</Title2>
      </h1>
      {state === "starting" && <Spinner label={RECORD_STARTING} />}
      {on && (
        <>
          <div className={styles.recordStatus}>
            <span className={styles.recordingDot} aria-hidden="true" />
            <Subtitle2>Listening</Subtitle2>
            <RecordingClock meter={meter} className={styles.clock} />
          </div>
          <div className={styles.meter} role="group" aria-label="Levels">
            <Body1>You</Body1>
            <RecordingLevel meter={meter} />
          </div>
        </>
      )}
      {(on || state === "starting") && (
        <div className={styles.buttons}>
          <Button
            appearance="primary"
            className={mergeClasses(styles.touchButton, styles.danger)}
            disabled={state === "stopping"}
            onClick={recording.stop}
          >
            Stop
          </Button>
        </div>
      )}
      {state === "ended" && (
        <div className={styles.recordStatus}>
          <Subtitle2>{RECORD_STOPPED}</Subtitle2>
          <RecordingClock meter={meter} className={styles.clock} />
        </div>
      )}
      {state === "ended" && status !== null && status.problem !== null && (
        <MessageBar intent="error" className={styles.note}>
          <MessageBarBody>{status.problem}</MessageBarBody>
        </MessageBar>
      )}
      {status !== null && status.note !== null && (
        <RecordingNote text={status.note} id={status.noteId} recordedMs={status.noteRecordedMs} />
      )}
      {error !== null && (
        <MessageBar intent="error" className={styles.note}>
          <MessageBarBody>{error}</MessageBarBody>
        </MessageBar>
      )}
      {(state === "idle" || state === "ended") && (
        <div className={styles.buttons}>
          <Button className={styles.touchButton} appearance="primary" onClick={recording.start}>
            {state === "ended" || error !== null ? RECORD_AGAIN : RECORD_START}
          </Button>
        </div>
      )}
      <Caption1 className={styles.muted}>{RECORD_KEPT}</Caption1>
    </>
  );
}

function SettingsPage({ timer, onNotices }: { timer: Timer; onNotices(): void }) {
  const styles = useStyles();
  const ipc = usePhoneIpc();
  const { choice, setChoice } = useThemeChoice();
  const themeId = useId();
  // The app's version; nothing is shown until it is known, and nothing if it cannot be read.
  const [version, setVersion] = useState<string | null>(null);
  useEffect(() => {
    let live = true;
    ipc.appInfo().then(
      (info) => live && setVersion(info.version),
      () => {},
    );
    return () => {
      live = false;
    };
  }, [ipc]);
  return (
    <>
      <h1 className={styles.heading}>
        <Title2>Settings</Title2>
      </h1>
      <section className={styles.section} aria-labelledby={themeId}>
        <Subtitle2 as="h2" id={themeId} className={styles.heading}>
          Theme
        </Subtitle2>
        <RadioGroup aria-labelledby={themeId} value={choice} onChange={(_, d) => setChoice(d.value as ThemeChoice)}>
          <Radio className={styles.radio} value="system" label="System" />
          <Radio className={styles.radio} value="light" label="Light" />
          <Radio className={styles.radio} value="dark" label="Dark" />
        </RadioGroup>
        <Caption1 className={styles.muted}>{PHONE_THEME_SYSTEM}</Caption1>
      </section>
      <VaultSection />
      <SummariesSection />
      <SyncSection timer={timer} />
      <ModelsSection timer={timer} />
      <section className={styles.section} aria-label="About">
        <Subtitle2 as="h2" className={styles.heading}>
          About
        </Subtitle2>
        <Body1>{PHONE_ABOUT}</Body1>
        {version !== null && <Caption1 className={styles.muted}>{versionLine(version)}</Caption1>}
        <div className={styles.buttons}>
          <Button className={styles.touchButton} onClick={onNotices}>
            {PHONE_NOTICES}
          </Button>
        </div>
      </section>
    </>
  );
}

/** The third-party notices the APK carries (T10.6d), read when the page opens: the text as it
 * is, scrolled with the page; a failed read says so and offers Try again. */
function NoticesPage({ onBack }: { onBack(): void }) {
  const styles = useStyles();
  const ipc = usePhoneIpc();
  const [text, setText] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [attempt, setAttempt] = useState(0);
  useEffect(() => {
    let live = true;
    setError(null);
    ipc.thirdPartyNotices().then(
      (t) => live && setText(t),
      (e: unknown) => live && setError(errorText(e)),
    );
    return () => {
      live = false;
    };
  }, [ipc, attempt]);
  return (
    <>
      <div className={styles.meetingTop}>
        <Button appearance="subtle" className={styles.back} aria-label="Back to Settings" icon={<BackIcon />} onClick={onBack}>
          Settings
        </Button>
        <h1 className={styles.heading}>
          <Title2>{PHONE_NOTICES}</Title2>
        </h1>
        <Caption1 className={mergeClasses(styles.muted, styles.noticesIntro)}>{PHONE_NOTICES_INTRO}</Caption1>
      </div>
      {error !== null && (
        <MessageBar intent="error" layout="multiline">
          <MessageBarBody>{error}</MessageBarBody>
          <MessageBarActions>
            <Button className={styles.touch} onClick={() => setAttempt((n) => n + 1)}>
              Try again
            </Button>
          </MessageBarActions>
        </MessageBar>
      )}
      {text === null && error === null && <Spinner label="Loading the notices" />}
      {text !== null && (
        <pre role="document" aria-label={PHONE_NOTICES} className={styles.notices}>
          {text}
        </pre>
      )}
    </>
  );
}

/** The phone's Sync words (T10.8d): the shared table's `phone.screen`, read by both suites. */
export const PHONE_SYNC = syncTable.phone.screen;

/** How often the Sync section reads whether sync runs while it is open and the phone is paired
 * (T10.8e; the desktop's devices refresh). */
export const SYNC_VIEW_POLL_MS = 10_000;

/** Calls `onChange` with what each sync tick brought to this phone (T10.8e, ids only) while the
 * calling screen is mounted. */
function useSyncEvents(onChange: (e: SyncEvent) => void) {
  const ipc = usePhoneIpc();
  const latest = useRef(onChange);
  latest.current = onChange;
  useEffect(() => {
    let live = true;
    let stop: (() => void) | undefined;
    ipc
      .onSyncEvent((e) => {
        if (live) latest.current(e);
      })
      .then(
        (s) => {
          if (live) stop = s;
          else s();
        },
        () => {},
      );
    return () => {
      live = false;
      stop?.();
    };
  }, [ipc]);
}

/** A device's name in the phone's list: this phone, the name it gives itself, else its short id. */
export function phoneDeviceName(d: SyncDeviceView): string {
  if (d.this_device) return PHONE_SYNC.this_device;
  return d.name ?? PHONE_SYNC.other_device.replace("{short_id}", () => d.short_id);
}

const EMPTY_JOIN: SyncForm = { address: "", secret: "", error: null };

/** This phone's name as its other devices show it (T10.8q), the desktop's name form: typed text
 * saved with its own button, a refusal under the field, and once saved the name Rust stored (an
 * empty field comes back as the phone's own name), so Save turns off again. */
function PhoneNameForm({
  view,
  busy,
  save,
}: {
  view: SyncView;
  busy: boolean;
  save: (name: string) => Promise<NameSaved>;
}) {
  const styles = useStyles();
  const [name, setName] = useState(view.device_name);
  const [error, setError] = useState<string | null>(null);
  return (
    <form
      aria-label={PHONE_SYNC.name_label}
      className={styles.syncForm}
      onSubmit={(e) => {
        e.preventDefault();
        void save(name).then((answer) => {
          if ("refused" in answer) {
            setError(answer.refused);
          } else {
            setError(null);
            setName(answer.saved);
          }
        });
      }}
    >
      <Field label={PHONE_SYNC.name_label} hint={PHONE_SYNC.name_explained} validationMessage={error ?? undefined}>
        {/* Not typed into while a save is in flight: the save's answer replaces the text. */}
        <Input value={name} disabled={busy} onChange={(_, d) => setName(d.value)} />
      </Field>
      <div className={styles.buttons}>
        <Button
          type="submit"
          className={styles.touchButton}
          disabled={busy || name.trim() === view.device_name}
        >
          {PHONE_SYNC.name_save}
        </Button>
      </div>
    </form>
  );
}

/** Sync (T10.8d): join a vault one of the person's computers set up, with its pairing code (the
 * desktop's own form), then the server, the devices, this phone's name (T10.8q), the Dictionary
 * and voiceprint switches and removing this phone, confirmed in place. The typed code is cleared after every attempt. Since
 * T10.8e sync runs while Earshot is open, and the section says whether it runs now, read again
 * every `SYNC_VIEW_POLL_MS` while the phone is paired. Nothing is shown until it is read. */
function SyncSection({ timer }: { timer: Timer }) {
  const styles = useStyles();
  const ipc = usePhoneIpc();
  const headingId = useId();
  const devicesId = useId();
  const [view, setView] = useState<SyncView | null>(null);
  const [readError, setReadError] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [join, setJoin] = useState<SyncForm>(EMPTY_JOIN);
  const [devices, setDevices] = useState<SyncDeviceView[] | null>(null);
  const [devicesError, setDevicesError] = useState<string | null>(null);
  const [confirming, setConfirming] = useState(false);
  useEffect(() => {
    let live = true;
    ipc.syncView().then(
      (v) => live && setView(v),
      (e: unknown) => live && setReadError(errorText(e)),
    );
    return () => {
      live = false;
    };
  }, [ipc]);
  const setUp = view?.set_up ?? false;
  // Whether sync runs changes with the screen and the relay: read again while paired; a failed
  // read keeps what is shown.
  useEffect(() => {
    if (!setUp) return;
    let live = true;
    const stop = timer.setInterval(() => {
      ipc.syncView().then(
        (v) => live && setView(v),
        () => {},
      );
    }, SYNC_VIEW_POLL_MS);
    return () => {
      live = false;
      stop();
    };
  }, [ipc, setUp, timer]);
  // The devices are asked of the relay once the phone is paired, and again after each join.
  useEffect(() => {
    setDevices(null);
    setDevicesError(null);
    if (!setUp) return;
    let live = true;
    ipc.syncDevices().then(
      (d) => live && setDevices(d),
      (e: unknown) => live && setDevicesError(errorText(e)),
    );
    return () => {
      live = false;
    };
  }, [ipc, setUp]);
  const joinState: JoinState = {
    join,
    setJoin,
    busy,
    joinWithCode: async () => {
      setBusy(true);
      try {
        const v = await ipc.joinSync(join.address, join.secret);
        setJoin({ ...EMPTY_JOIN, address: join.address });
        setView(v);
        return v.set_up;
      } catch (e) {
        const message = errorText(e);
        setJoin({ address: join.address, secret: "", error: message });
        // A phone paired meanwhile (`already_paired`) is told to remove itself first: read again,
        // and when it is paired show that, with Remove, and the refusal there. A failed read
        // keeps what is shown.
        try {
          const now = await ipc.syncView();
          if (now.set_up) {
            // Shown above the parts instead: a later removal brings back a clean join form.
            setJoin({ ...EMPTY_JOIN, address: join.address });
            setError(message);
            setView(now);
          }
        } catch {
          // Kept as shown.
        }
        return false;
      } finally {
        setBusy(false);
      }
    },
  };
  const saveName = async (name: string): Promise<NameSaved> => {
    setBusy(true);
    setError(null);
    try {
      const v = await ipc.setSyncDeviceName(name);
      setView(v);
      return { saved: v.device_name };
    } catch (e) {
      return { refused: errorText(e) };
    } finally {
      setBusy(false);
    }
  };
  const change = (step: () => Promise<SyncView>) => {
    if (busy) return;
    setBusy(true);
    setError(null);
    step().then(
      (v) => {
        setView(v);
        setBusy(false);
      },
      (e: unknown) => {
        setError(errorText(e));
        setBusy(false);
        // What Rust holds after a refusal (a removal that failed may have changed what runs)
        // comes with a fresh read; a failed read keeps what is shown.
        ipc.syncView().then(setView, () => {});
      },
    );
  };
  return (
    <section className={styles.section} aria-labelledby={headingId}>
      <Subtitle2 as="h2" id={headingId} className={styles.heading}>
        Sync
      </Subtitle2>
      {readError !== null && (
        <MessageBar intent="error" className={styles.note}>
          <MessageBarBody>{readError}</MessageBarBody>
        </MessageBar>
      )}
      {view !== null && !view.set_up && (
        <>
          <Caption1 className={styles.muted}>{PHONE_SYNC.intro}</Caption1>
          <Body1>{PHONE_SYNC.join_how}</Body1>
          <div className={styles.syncForm}>
            <JoinWithCodeForm state={joinState} />
          </div>
        </>
      )}
      {view !== null && view.set_up && (
        <>
          <Caption1 className={styles.muted}>Server</Caption1>
          <Body1 className={styles.rowTitle}>{view.address ?? "Not usable"}</Body1>
          <Body1>{view.running ? PHONE_SYNC.running : PHONE_SYNC.not_running}</Body1>
          {[view.address_problem, view.problem, view.refused_note, error].map(
            (text, i) =>
              text !== null && (
                <MessageBar key={i} intent={i === 3 ? "error" : "warning"} className={styles.note}>
                  <MessageBarBody>{text}</MessageBarBody>
                </MessageBar>
              ),
          )}
          <Subtitle2 as="h3" id={devicesId} className={styles.heading}>
            {PHONE_SYNC.devices}
          </Subtitle2>
          {devicesError !== null && (
            <MessageBar intent="error" className={styles.note}>
              <MessageBarBody>{devicesError}</MessageBarBody>
            </MessageBar>
          )}
          {devices !== null && (
            <ul aria-labelledby={devicesId} className={styles.modelList}>
              {devices.map((d) => (
                <li key={d.id}>
                  <Body1 className={styles.rowTitle}>{phoneDeviceName(d)}</Body1>
                  <Caption1 className={styles.rowLine}>{deviceState(d, view)}</Caption1>
                </li>
              ))}
            </ul>
          )}
          <PhoneNameForm view={view} busy={busy} save={saveName} />
          <Switch
            className={styles.radio}
            label="Sync Dictionary words"
            checked={view.dictionary}
            disabled={busy}
            onChange={(_, d) => change(() => ipc.setSyncDictionary(d.checked))}
          />
          <Caption1 className={styles.muted}>{PHONE_SYNC.dictionary_explained}</Caption1>
          <Switch
            className={styles.radio}
            label="Sync voiceprints"
            checked={view.voiceprints}
            disabled={busy}
            onChange={(_, d) => change(() => ipc.setSyncVoiceprints(d.checked))}
          />
          <Caption1 className={styles.muted}>{PHONE_SYNC.voiceprints_explained}</Caption1>
          {confirming ? (
            <div role="group" aria-label={PHONE_SYNC.remove} className={styles.section}>
              <Body1>{PHONE_SYNC.remove_explained}</Body1>
              <div className={styles.buttons}>
                <Button
                  className={styles.touchButton}
                  appearance="primary"
                  disabled={busy}
                  onClick={() => {
                    setConfirming(false);
                    change(() =>
                      ipc.removeSyncDevice().then((v) => {
                        // A removed phone comes back to an empty join form.
                        if (!v.set_up) setJoin(EMPTY_JOIN);
                        return v;
                      }),
                    );
                  }}
                >
                  Remove
                </Button>
                <Button className={styles.touchButton} onClick={() => setConfirming(false)}>
                  Cancel
                </Button>
              </div>
            </div>
          ) : (
            <div className={styles.buttons}>
              <Button className={styles.touchButton} disabled={busy} onClick={() => setConfirming(true)}>
                {PHONE_SYNC.remove}
              </Button>
            </div>
          )}
        </>
      )}
    </section>
  );
}

/** The Obsidian vault folder (T10.5bc): choose it with Android's folder picker, see its name,
 * clear it, and a note when it can no longer be written to. Nothing is shown until it is read. */
function VaultSection() {
  const styles = useStyles();
  const ipc = usePhoneIpc();
  const headingId = useId();
  const [view, setView] = useState<PhoneVaultView | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // The first read failed: Choose folder is still offered, with the error.
  const [readFailed, setReadFailed] = useState(false);
  useEffect(() => {
    let live = true;
    ipc.phoneVault().then(
      (v) => live && setView(v),
      (e: unknown) => {
        if (!live) return;
        setError(errorText(e));
        setReadFailed(true);
      },
    );
    return () => {
      live = false;
    };
  }, [ipc]);
  const run = (step: () => Promise<PhoneVaultView | null>) => {
    if (busy) return;
    setBusy(true);
    setError(null);
    step().then(
      (v) => {
        if (v !== null) setView(v);
        setBusy(false);
      },
      (e: unknown) => {
        setError(errorText(e));
        setBusy(false);
      },
    );
  };
  const chosen = view?.name ?? null;
  return (
    <section className={styles.section} aria-labelledby={headingId}>
      <Subtitle2 as="h2" id={headingId} className={styles.heading}>
        Obsidian vault
      </Subtitle2>
      <Caption1 className={styles.muted}>{PHONE_VAULT_INTRO}</Caption1>
      {view !== null &&
        (chosen === null ? (
          <Body1>{PHONE_VAULT_NONE}</Body1>
        ) : (
          <Body1 className={styles.rowTitle}>{vaultFolderLine(chosen)}</Body1>
        ))}
      {view !== null && chosen !== null && !view.usable && (
        <MessageBar intent="warning" className={styles.note}>
          <MessageBarBody>{PHONE_VAULT_LOST}</MessageBarBody>
        </MessageBar>
      )}
      {error !== null && (
        <MessageBar intent="error" className={styles.note}>
          <MessageBarBody>{error}</MessageBarBody>
        </MessageBar>
      )}
      {(view !== null || readFailed) && (
        <div className={styles.buttons}>
          <Button className={styles.touchButton} appearance="primary" onClick={() => run(() => ipc.choosePhoneVault())}>
            {PHONE_VAULT_CHOOSE}
          </Button>
          {chosen !== null && (
            <Button className={styles.touchButton} onClick={() => run(() => ipc.clearPhoneVault())}>
              {PHONE_VAULT_CLEAR}
            </Button>
          )}
        </div>
      )}
    </section>
  );
}

/** The services the phone's online row offers, in the desktop picker's order: Claude Code and
 * Codex run only on a computer (T10.10). */
export const PHONE_SERVICES: readonly PhoneServiceChoice[] = ["AnthropicApi", "OwnServer"];

/** The online row's key (the desktop's `ONLINE_ROW_KEY`). */
const ONLINE_ROW = "online";

/** `next` with the computers `last` listed that `next` does not hold (a change's answer lists
 * none: only the section's opening asks the relay). */
export function keepListed(next: PhoneSummariesView, last: PhoneSummariesView | null): PhoneSummariesView {
  if (last === null) return next;
  const kept = last.offered.filter((o) => !next.offered.some((n) => sameStep(n.step, o.step)));
  return { ...next, offered: [...next.offered, ...kept] };
}

/** A row of the phone's list: a computer, or the one online service row. */
type PhoneRow = { type: "step"; view: StepView } | { type: "online" };

/** Who writes this phone's summaries (T10.9b): the desktop's writer rows for the user's
 * computers (from the vault's device list) and one online service row whose picker offers the
 * Anthropic API or your own server, ticked in order, at most `max_steps`; nothing ticked is no
 * summary. Under it, the picked service's setup (the desktop's endpoint form: address, model and
 * the API key, kept in Android Keystore). Every change saves at once; a change while one is
 * saving is ignored, and the keyboard focus goes back to the control used, on its row. */
function SummariesSection() {
  const styles = useStyles();
  const ipc = usePhoneIpc();
  const headingId = useId();
  const listLabel = useId();
  const list = useRef<HTMLUListElement>(null);
  const focusNext = useRef<{ key: string; control: RowControl } | null>(null);
  const [view, setView] = useState<PhoneSummariesView | null>(null);
  const [readError, setReadError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const busyNow = useRef(false);
  const [full, setFull] = useState(false);
  const [endpointRequest, setEndpointRequest] = useState(0);
  const [endpointReveal, setEndpointReveal] = useState(0);
  useEffect(() => {
    let live = true;
    ipc.phoneSummaries(true).then(
      (v) => live && setView(v),
      (e: unknown) => live && setReadError(errorText(e)),
    );
    return () => {
      live = false;
    };
  }, [ipc]);
  // Back to the control used, on its row, once the change shows (the desktop's rule).
  useEffect(() => {
    const next = focusNext.current;
    if (next === null || busy || list.current === null) return;
    focusNext.current = null;
    const row = [...list.current.querySelectorAll<HTMLElement>("li[data-step]")].find(
      (r) => r.dataset.step === next.key,
    );
    const control = (c: RowControl) => row?.querySelector<HTMLElement>(`[data-control="${c}"]`) ?? null;
    let target = control(next.control);
    if ((next.control === "up" || next.control === "down") && (target === null || (target as HTMLButtonElement).disabled)) {
      target = control(next.control === "up" ? "down" : "up");
      if (target !== null && (target as HTMLButtonElement).disabled) target = null;
    }
    (target ?? control("tick"))?.focus();
  });
  // One change at a time: the section as stored, or the refusal (fixed copy) and nothing. A
  // change's answer lists no computers (only the opening asks the relay), so the ones last
  // listed are kept; a change stored whose read failed is read again here without listing, and
  // if that fails too the section says it could not be read: the change stands, and answers as
  // stored (`stored: true` with no view), so a form clears what it saved (a typed key above all).
  const apply = async (
    step: () => Promise<PhoneSummariesView | null>,
  ): Promise<{ stored: boolean; view: PhoneSummariesView | null }> => {
    if (busyNow.current) return { stored: false, view: null };
    busyNow.current = true;
    setBusy(true);
    setNotice(null);
    let v: PhoneSummariesView | null;
    try {
      v = await step();
    } catch (e) {
      setNotice(errorText(e));
      busyNow.current = false;
      setBusy(false);
      return { stored: false, view: null };
    }
    try {
      if (v === null) {
        try {
          v = await ipc.phoneSummaries(false);
        } catch (e) {
          setReadError(errorText(e));
          return { stored: true, view: null };
        }
      }
      const answered = v;
      setReadError(null);
      setView((last) => keepListed(answered, last));
      return { stored: true, view: answered };
    } finally {
      busyNow.current = false;
      setBusy(false);
    }
  };
  const locked = view === null;
  const stored: StepChoice[] = view?.steps.map((s) => s.step) ?? [];
  const maxSteps = view?.max_steps ?? 3;
  const online: OnlineRowView = view?.online ?? { service: null, step: null, reason: null, label: null, destination: null };
  const endpointAt = stored.findIndex((s) => s.kind === "Endpoint");
  const endpointTicked = endpointAt >= 0;
  const hasEndpoint = view !== null && view.endpoint.url !== "" && view.endpoint.model !== "";
  const keyOf = (step: StepChoice) => (step.kind === "Endpoint" ? ONLINE_ROW : stepKey(step));
  const save = (steps: StepChoice[], focus: { key: string; control: RowControl }) => {
    if (locked || busyNow.current) return;
    setFull(false);
    focusNext.current = focus;
    void apply(() => ipc.setPhoneSummaryOrder(steps, null));
  };
  const tickOne = (step: StepChoice, on: boolean) => {
    const focus = { key: keyOf(step), control: "tick" as const };
    if (!on) {
      save(
        stored.filter((s) => !sameStep(s, step)),
        focus,
      );
      return;
    }
    if (stored.length >= maxSteps) {
      setFull(true);
      return;
    }
    save([...stored, step], focus);
  };
  const move = (index: number, by: -1 | 1, from: RowControl) => {
    const to = index + by;
    if (to < 0 || to >= stored.length) return;
    const next = [...stored];
    [next[index], next[to]] = [next[to], next[index]];
    save(next, { key: keyOf(stored[index]), control: from });
  };
  // The picker: applied at once. A pick that left the endpoint unticked because it is not set up
  // opens its setup, the focus staying on the picker (the desktop's rule).
  const pick = (service: PhoneServiceChoice) => {
    if (locked || busyNow.current || service === online.service) return;
    setFull(false);
    setEndpointRequest(0);
    setEndpointReveal(0);
    focusNext.current = { key: ONLINE_ROW, control: "picker" };
    void apply(() => ipc.pickPhoneService(service)).then(({ view: v }) => {
      if (v !== null && endpointTicked && !v.steps.some((s) => s.step.kind === "Endpoint")) {
        setEndpointReveal((n) => n + 1);
      }
    });
  };
  // The endpoint form's save: a set-up endpoint keeps its place; one set up now is ticked last.
  const useEndpoint = async (change: Partial<SummarySettingsValue>): Promise<boolean> => {
    if (view === null) return false;
    const fields = { url: change.url ?? view.endpoint.url, model: change.model ?? view.endpoint.model };
    setFull(false);
    if (endpointTicked || hasEndpoint) return (await apply(() => ipc.setPhoneSummaryOrder(stored, fields))).stored;
    if (stored.length >= maxSteps) {
      setFull(true);
      return false;
    }
    return (await apply(() => ipc.setPhoneSummaryOrder([...stored, { kind: "Endpoint" }], fields))).stored;
  };
  const viewOf = (step: StepChoice): StepView | undefined =>
    view?.steps.find((v) => sameStep(v.step, step)) ?? view?.offered.find((v) => sameStep(v.step, step));
  const rows: PhoneRow[] = [
    ...stored.flatMap((s): PhoneRow[] => {
      if (s.kind === "Endpoint") return [{ type: "online" }];
      const v = viewOf(s);
      return v === undefined ? [] : [{ type: "step", view: v }];
    }),
    ...(view?.offered ?? [])
      .filter((o) => !stored.some((s) => sameStep(s, o.step)))
      .map((v): PhoneRow => ({ type: "step", view: v })),
    ...(endpointTicked ? [] : [{ type: "online" } as const]),
  ];
  const service = online.service as PhoneServiceChoice | null;
  const onlineRow = () => {
    const step: StepChoice | null = endpointTicked ? stored[endpointAt] : online.step;
    return (
      <WriterRow
        key={ONLINE_ROW}
        view={{
          step: step ?? { kind: "Endpoint" },
          label: online.label ?? ORDER_COPY.page.online_service,
          destination: online.destination ?? "",
        }}
        rowKey={ONLINE_ROW}
        rank={endpointTicked ? endpointAt + 1 : null}
        first={endpointAt === 0}
        last={endpointAt === stored.length - 1}
        disabled={locked}
        reason={endpointTicked ? null : online.reason}
        // With no service picked the picker itself says "Choose a service": said once.
        showReason={service !== null}
        picker={(
          <ServicePicker<PhoneServiceChoice>
            service={service}
            services={PHONE_SERVICES}
            orientation="vertical"
            disabled={locked}
            onPick={pick}
          />
        )}
        onTick={(on) => {
          if (step !== null) tickOne(step, on);
        }}
        onMove={(by, from) => move(endpointAt, by, from)}
        onSetUp={service !== null && online.step === null ? () => setEndpointRequest((n) => n + 1) : undefined}
      />
    );
  };
  return (
    <section className={mergeClasses(styles.section, styles.summaries)} aria-labelledby={headingId}>
      <Subtitle2 as="h2" id={headingId} className={styles.heading}>
        Summaries
      </Subtitle2>
      <Caption1 className={styles.muted}>{ORDER_COPY.phone.intro}</Caption1>
      {readError !== null && (
        <MessageBar intent="error" layout="multiline" className={styles.note}>
          <MessageBarBody>
            <MessageBarTitle>{ORDER_COPY.page.not_read}</MessageBarTitle>
            {readError}
          </MessageBarBody>
        </MessageBar>
      )}
      {view === null && readError === null && <Spinner size="tiny" label={ORDER_COPY.page.reading} />}
      {view !== null && (
        <>
          <span id={listLabel} hidden>
            {ORDER_COPY.page.list}
          </span>
          <ul ref={list} className={styles.modelList} aria-labelledby={listLabel}>
            {rows.map((row) => {
              if (row.type === "online") return onlineRow();
              const at = stored.findIndex((s) => sameStep(s, row.view.step));
              return (
                <WriterRow
                  key={stepKey(row.view.step)}
                  view={row.view}
                  rank={at < 0 ? null : at + 1}
                  first={at === 0}
                  last={at === stored.length - 1}
                  disabled={locked}
                  reason={null}
                  onTick={(on) => tickOne(row.view.step, on)}
                  onMove={(by, from) => move(at, by, from)}
                />
              );
            })}
          </ul>
          {stored.length === 0 && <Body1>{ORDER_COPY.phone.nothing_chosen}</Body1>}
          {full && (
            <MessageBar intent="warning" layout="multiline" className={styles.note}>
              <MessageBarBody>{fillCopy(ORDER_COPY.page.too_many, { n: String(maxSteps) })}</MessageBarBody>
            </MessageBar>
          )}
          {view.agent_cli_note !== null && (
            <MessageBar intent="info" layout="multiline" className={styles.note}>
              <MessageBarBody>{view.agent_cli_note}</MessageBarBody>
            </MessageBar>
          )}
          {view.devices_problem !== null && <Caption1 className={styles.muted}>{view.devices_problem}</Caption1>}
          {view.notes.map((n) => (
            <Caption1 key={n} className={styles.muted}>
              {n}
            </Caption1>
          ))}
        </>
      )}
      {notice !== null && (
        <MessageBar intent="error" layout="multiline" className={styles.note}>
          <MessageBarBody>{notice}</MessageBarBody>
        </MessageBar>
      )}
      {/* Android Keystore could not be read: said here, whether the setup is open or folded. */}
      {view?.key_problem != null && notice !== view.key_problem && (
        <MessageBar intent="error" layout="multiline" className={styles.note}>
          <MessageBarBody>{view.key_problem}</MessageBarBody>
        </MessageBar>
      )}
      {view !== null && service !== null && (
        <EndpointForm
          state={{
            busy,
            // The phone says a Keystore it cannot read in its own words, above the form.
            keyError: null,
            keyUnreadable: false,
            saveKey: async (key) => (await apply(() => ipc.setPhoneApiKey(key))).stored,
            removeKey: async () => {
              await apply(() => ipc.removePhoneApiKey());
            },
          }}
          settings={{
            value: view.endpoint,
            anthropic_url: view.anthropic_url,
            endpoint_host: view.endpoint_host,
            endpoint_local: view.endpoint_local,
          }}
          keySaved={view.key_problem !== null ? null : view.key_saved}
          inUse={endpointTicked}
          saveOnly={hasEndpoint && !endpointTicked}
          onUse={useEndpoint}
          locked={locked}
          openRequest={endpointRequest}
          revealRequest={endpointReveal}
          keyHint={ORDER_COPY.phone.key_hint}
          serverHint={ORDER_COPY.phone.server_hint}
          // The disclosure (PLAN 3.9) in the phone's words, shown before the service is ticked.
          disclosure={(host) => fillCopy(ORDER_COPY.phone.remote_warning, { host })}
          discloseTyped
        />
      )}
    </section>
  );
}

/** The models the phone needs (T10.4g): each with its size and state, Download (or Continue
 * download), Stop while it downloads, Remove when Rust offers it, and why its last download failed.
 * Progress is asked for every `MODELS_POLL_MS` while anything downloads; an answer older than one
 * already shown is dropped. Nothing is shown until the list is read. */
function ModelsSection({ timer }: { timer: Timer }) {
  const styles = useStyles();
  const ipc = usePhoneIpc();
  const headingId = useId();
  const [view, setView] = useState<PhoneModelsView | null>(null);
  const [error, setError] = useState<string | null>(null);
  const sent = useRef(0);
  const applied = useRef(0);
  const live = useRef(true);
  const apply = useCallback((n: number, v: PhoneModelsView) => {
    if (!live.current || n <= applied.current) return;
    applied.current = n;
    setView(v);
  }, []);
  const read = useCallback(
    (first: boolean) => {
      const n = ++sent.current;
      ipc.phoneModels().then(
        (v) => apply(n, v),
        (e: unknown) => {
          // A failed poll keeps the list shown; only the first read reports.
          if (first && live.current) setError(errorText(e));
        },
      );
    },
    [ipc, apply],
  );
  useEffect(() => {
    live.current = true;
    read(true);
    return () => {
      live.current = false;
    };
  }, [read]);
  const downloading = view?.models.some((m) => m.downloading) ?? false;
  useEffect(() => {
    if (!downloading) return;
    return timer.setInterval(() => read(false), MODELS_POLL_MS);
  }, [downloading, timer, read]);
  const run = (step: () => Promise<PhoneModelsView>) => {
    setError(null);
    const n = ++sent.current;
    step().then(
      (v) => apply(n, v),
      (e: unknown) => {
        if (!live.current) return;
        setError(errorText(e));
        // What Rust holds after a refusal comes with the next answer.
        read(false);
      },
    );
  };
  return (
    <section className={styles.section} aria-labelledby={headingId}>
      <Subtitle2 as="h2" id={headingId} className={styles.heading}>
        {PHONE_MODELS_HEADING}
      </Subtitle2>
      <Caption1 className={styles.muted}>{PHONE_MODELS_INTRO}</Caption1>
      {error !== null && (
        <MessageBar intent="error" className={styles.note}>
          <MessageBarBody>{error}</MessageBarBody>
        </MessageBar>
      )}
      {view !== null && <Body1 className={styles.rowTitle}>{toDownloadLine(view)}</Body1>}
      {view !== null && (
        <ul aria-labelledby={headingId} className={styles.modelList}>
          {view.models.map((m) => (
            <PhoneModelRow
              key={m.name}
              model={m}
              onDownload={() => run(() => ipc.downloadPhoneModel(m.name))}
              onStop={() => run(() => ipc.stopPhoneModelDownload(m.name))}
              onRemove={() => run(() => ipc.removePhoneModel(m.name))}
            />
          ))}
        </ul>
      )}
    </section>
  );
}

function PhoneModelRow({
  model: m,
  onDownload,
  onStop,
  onRemove,
}: {
  model: PhoneModelItem;
  onDownload(): void;
  onStop(): void;
  onRemove(): void;
}) {
  const styles = useStyles();
  const lineId = useId();
  return (
    <li className={styles.modelRow} aria-describedby={lineId}>
      <Body1 className={styles.rowTitle}>{m.title}</Body1>
      <Caption1 id={lineId} className={styles.muted}>
        {modelStateLine(m)}
      </Caption1>
      {m.downloading && (
        <ProgressBar
          value={m.size > 0 ? Math.min(1, m.held / m.size) : 0}
          aria-label={modelButtonName("Downloading", m)}
        />
      )}
      {m.problem !== null && (
        <MessageBar intent="error" className={styles.note}>
          <MessageBarBody>{m.problem}</MessageBarBody>
        </MessageBar>
      )}
      <div className={styles.buttons}>
        {m.downloading ? (
          <Button className={styles.touchButton} aria-label={modelButtonName(PHONE_MODEL_STOP, m)} onClick={onStop}>
            {PHONE_MODEL_STOP}
          </Button>
        ) : (
          m.installed !== "yes" && (
            <Button
              className={styles.touchButton}
              appearance="primary"
              aria-label={modelButtonName(downloadLabel(m), m)}
              onClick={onDownload}
            >
              {downloadLabel(m)}
            </Button>
          )
        )}
        {m.removable && (
          <Button className={styles.touchButton} aria-label={modelButtonName(PHONE_MODEL_REMOVE, m)} onClick={onRemove}>
            {PHONE_MODEL_REMOVE}
          </Button>
        )}
      </div>
    </li>
  );
}

function Icon({ children }: { children: ReactNode }) {
  return (
    <svg
      width="24"
      height="24"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.6"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      {children}
    </svg>
  );
}

function MeetingsIcon() {
  return (
    <Icon>
      <path d="M5 6h14M5 12h14M5 18h9" />
    </Icon>
  );
}

function RecordIcon() {
  return (
    <Icon>
      <rect x="9" y="3" width="6" height="11" rx="3" />
      <path d="M6 11a6 6 0 0 0 12 0M12 17v4" />
    </Icon>
  );
}

function SettingsIcon() {
  return (
    <Icon>
      <circle cx="12" cy="12" r="3" />
      <path d="M12 3v2.5M12 18.5V21M3 12h2.5M18.5 12H21M5.6 5.6l1.8 1.8M16.6 16.6l1.8 1.8M5.6 18.4l1.8-1.8M16.6 7.4l1.8-1.8" />
    </Icon>
  );
}

function BackIcon() {
  return (
    <Icon>
      <path d="M15 5l-7 7 7 7" />
    </Icon>
  );
}
