// The app window (docs/ui-design.md "Shape"): the meeting list on the left, the selected
// meeting, the meeting screen (T7.2) or the empty state on the right; while recording it
// can shrink to the compact listening card. A meeting that has ended shows its own page, with
// how its finishing goes at the top (T12.28). "Settings" replaces the window with the
// Settings screen (T7.4f) until "Back to meetings".

import {
  Badge,
  Body1,
  Button,
  Caption1,
  Caption1Strong,
  Dialog,
  DialogActions,
  DialogBody,
  DialogContent,
  DialogSurface,
  DialogTitle,
  Field,
  Input,
  Menu,
  MenuDivider,
  MenuItem,
  MenuItemRadio,
  MenuList,
  MenuPopover,
  MenuTrigger,
  MessageBar,
  MessageBarActions,
  MessageBarBody,
  MessageBarTitle,
  Radio,
  RadioGroup,
  Spinner,
  Title2,
  makeStyles,
  mergeClasses,
  tokens,
  useFocusFinders,
  useRestoreFocusTarget,
} from "@fluentui/react-components";
import {
  type ReactNode,
  memo,
  useCallback,
  useEffect,
  useId,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";

import {
  type CaptureMode,
  DATA_FOLDER_KIND,
  type DeleteAsk,
  type FolderListItem,
  type Ipc,
  IpcFailure,
  type JobKind,
  type MeetingEvent,
  type MeetingListItem,
  NEWER_DATA_KIND,
  type RecoveredRecording,
  type SummaryEvent,
  errorText,
  useIpc,
} from "../ipc";
import {
  CompactCard,
  MeetingStatus,
  NewMeetingView,
  RecordingView,
} from "../meeting/MeetingViews";
import { failureText } from "../detail/detail";
import { type JobView, MeetingDetailView, isTerminal } from "../detail/MeetingDetailView";
import { FirstRunWizard, NO_MODEL_NOTE } from "../firstRun/FirstRunWizard";
import { useLiveMeeting, useLocalDay } from "../meeting/hooks";
import { useCollapsedGroups } from "./collapsedGroups";
import { type SettingsSection, SettingsView } from "../settings/SettingsView";
import { useThemeChoice } from "../theme/EarshotThemeProvider";
import { type Timer, realTimer } from "../time";
import { DamageBanner, DamagedDetails, useDamageBanner } from "./DamagedDetails";
import { MeetingSearchBox, MeetingSearchResults, useMeetingSearch } from "./MeetingSearch";
import { ALL_MEETINGS_KEY, type FolderEdit, FolderGroup, NEW_FOLDER_KEY } from "./Folders";
import { folderDeletionCopy, meetingCount, meetingsInFolder } from "./folderRules";
import {
  type DayGroup,
  type MeetingWork,
  type RowDot,
  displayTitle,
  groupByDay,
  keepUnchanged,
  RECOVERED_TITLE,
  recoveredText,
  rowDot,
  secondaryLine,
  workOfStep,
} from "./meetings";
import { openMenuFromKeyboard } from "./menuKeys";
import { STOPPING_TEXT, deleteQuestion, isStuck, stopsWork } from "./deleteQuestion";
import { DataFolderScreen } from "./DataFolderScreen";
import { ErrorBar } from "./ErrorBar";
import { NewerDataScreen } from "./NewerDataScreen";
import { PAGE_MIN_WIDTH, SIDEBAR_MIN, SidebarSplitter, useSidebarWidth } from "./SidebarSplitter";

const useStyles = makeStyles({
  root: {
    display: "flex",
    height: "100%",
    minHeight: 0,
  },
  pane: {
    display: "flex",
    flexDirection: "column",
    flexShrink: 0,
    // The page keeps `PAGE_MIN_WIDTH` whatever width is stored (SidebarSplitter); in a window
    // too narrow for both, the sidebar's minimum wins (CSS: min-width over max-width).
    maxWidth: `calc(100vw - ${PAGE_MIN_WIDTH}px)`,
    minWidth: `${SIDEBAR_MIN}px`,
    backgroundColor: tokens.colorNeutralBackground2,
  },
  paneTop: {
    display: "flex",
    flexDirection: "column",
    gap: tokens.spacingVerticalS,
    padding: tokens.spacingVerticalM,
    paddingLeft: tokens.spacingHorizontalM,
    paddingRight: tokens.spacingHorizontalM,
  },
  fullWidth: {
    width: "100%",
  },
  listArea: {
    flexGrow: 1,
    overflowY: "auto",
    paddingLeft: tokens.spacingHorizontalS,
    paddingRight: tokens.spacingHorizontalS,
  },
  list: {
    listStyleType: "none",
    margin: 0,
    padding: 0,
  },
  group: {
    marginBottom: tokens.spacingVerticalM,
  },
  groupHeadingLine: {
    margin: 0,
    fontSize: "inherit",
    fontWeight: "inherit",
  },
  groupToggle: {
    display: "flex",
    alignItems: "center",
    gap: tokens.spacingHorizontalXS,
    width: "100%",
    margin: 0,
    border: "none",
    borderRadius: tokens.borderRadiusMedium,
    backgroundColor: "transparent",
    cursor: "pointer",
    paddingTop: tokens.spacingVerticalXS,
    paddingBottom: tokens.spacingVerticalXS,
    paddingLeft: tokens.spacingHorizontalS,
    color: tokens.colorNeutralForeground3,
    textAlign: "start",
    ":hover": { color: tokens.colorNeutralForeground2, backgroundColor: tokens.colorSubtleBackgroundHover },
    ":focus-visible": { outline: `2px solid ${tokens.colorStrokeFocus2}`, outlineOffset: "-2px" },
  },
  groupCount: {
    color: tokens.colorNeutralForeground4,
  },
  wizardFrame: {
    display: "flex",
    flexDirection: "column",
    height: "100%",
    minHeight: 0,
  },
  wizardBody: {
    flexGrow: 1,
    minHeight: 0,
  },
  // The row's trash can stays out of the way until the pointer or keyboard focus is on the row.
  // A touch screen has no hover, so it always shows there.
  rowItem: {
    position: "relative",
    ":hover .earshot-row-delete": { opacity: 1, transform: "translateX(0)" },
    ":has(:focus-visible) .earshot-row-delete": { opacity: 1, transform: "translateX(0)" },
    ":hover .earshot-row-title": { paddingRight: "24px" },
    ":has(:focus-visible) .earshot-row-title": { paddingRight: "24px" },
    "@media (hover: none)": {
      "& .earshot-row-delete": { opacity: 1, transform: "translateX(0)" },
      "& .earshot-row-title": { paddingRight: "24px" },
    },
  },
  rowDelete: {
    position: "absolute",
    top: tokens.spacingVerticalXS,
    right: tokens.spacingHorizontalXS,
    opacity: 0,
    transform: "translateX(8px)",
    transitionProperty: "opacity, transform",
    transitionDuration: tokens.durationFaster,
    "@media (prefers-reduced-motion: reduce)": { transitionDuration: "0.01ms" },
  },
  row: {
    width: "100%",
    height: "auto",
    justifyContent: "flex-start",
    textAlign: "left",
    paddingTop: tokens.spacingVerticalS,
    paddingBottom: tokens.spacingVerticalS,
    paddingLeft: tokens.spacingHorizontalS,
    paddingRight: tokens.spacingHorizontalS,
  },
  rowSelected: {
    backgroundColor: tokens.colorSubtleBackgroundSelected,
  },
  rowText: {
    display: "flex",
    flexDirection: "column",
    minWidth: 0,
    width: "100%",
  },
  rowTitle: {
    overflow: "hidden",
    textOverflow: "ellipsis",
    whiteSpace: "nowrap",
  },
  rowMeta: {
    display: "flex",
    alignItems: "center",
    gap: tokens.spacingHorizontalXS,
    color: tokens.colorNeutralForeground3,
  },
  // One dot style for every state (T12.76), the recording dot's; the word beside it says the same.
  statusDot: {
    width: "8px",
    height: "8px",
    borderRadius: tokens.borderRadiusCircular,
    flexShrink: 0,
  },
  recordingDot: { backgroundColor: tokens.colorStatusDangerBackground3 },
  workingDot: { backgroundColor: tokens.colorStatusSuccessBackground3 },
  newSummaryDot: { backgroundColor: tokens.colorBrandBackground },
  paneBottom: {
    padding: tokens.spacingVerticalS,
    borderTop: `${tokens.strokeWidthThin} solid ${tokens.colorNeutralStroke2}`,
  },
  settings: {
    width: "100%",
    justifyContent: "flex-start",
  },
  updateMark: {
    display: "inline-block",
    width: "8px",
    height: "8px",
    marginLeft: tokens.spacingHorizontalS,
    borderRadius: tokens.borderRadiusCircular,
    backgroundColor: tokens.colorBrandBackground,
    flexShrink: 0,
  },
  detail: {
    flexGrow: 1,
    minWidth: 0,
    display: "flex",
    flexDirection: "column",
    padding: tokens.spacingHorizontalXXL,
    gap: tokens.spacingVerticalM,
    overflowY: "auto",
    // Keyboard focus never lands behind the meeting's sticky header and tabs.
    scrollPaddingTop: "144px",
    // Covers the top padding while the pane scrolls, so nothing shows above a sticky header.
    "::before": {
      content: '""',
      display: "block",
      position: "sticky",
      top: `calc(-1 * ${tokens.spacingHorizontalXXL})`,
      zIndex: 1,
      flexShrink: 0,
      height: tokens.spacingHorizontalXXL,
      marginTop: `calc(-1 * ${tokens.spacingHorizontalXXL})`,
      marginBottom: `calc(-1 * ${tokens.spacingVerticalM})`,
      backgroundColor: tokens.colorNeutralBackground1,
    },
  },
  notice: {
    alignSelf: "flex-start",
  },
  heading: {
    margin: 0,
  },
  emptyFolder: {
    display: "block",
    paddingLeft: tokens.spacingHorizontalS,
    color: tokens.colorNeutralForeground3,
  },
  empty: {
    flexGrow: 1,
    display: "flex",
    flexDirection: "column",
    alignItems: "center",
    justifyContent: "center",
    gap: tokens.spacingVerticalM,
    textAlign: "center",
  },
});

export interface AppShellProps {
  /** The clock used to group meetings by day (default: the timer's). */
  now?: () => number;
  /** The clock and timers of the meeting screen (injected so tests never use real time). */
  timer?: Timer;
  /** A small notice shown at the top of the meeting pane (the browser preview's badge). */
  notice?: ReactNode;
  /** Also told when "Settings" opens the Settings screen. */
  onOpenSettings?: () => void;
  /** Also told when a notification's "Name voices" opens the meeting's Speakers panel. */
  onNameVoices?: (meetingId: string) => void;
}

type Load =
  | { status: "loading" }
  | { status: "failed"; message: string }
  // The database was saved by a newer Earshot: nothing can be read until it is installed.
  | { status: "newer" }
  // The data folder could not be opened at the start (T9.23): Try again restarts Earshot.
  | { status: "dataFolder"; message: string }
  // `stale`: why the latest read failed, in the app's words (T14.16). The meetings and folders
  // are then the last ones read: a read that fails takes nothing off the screen.
  | {
      status: "loaded";
      meetings: MeetingListItem[];
      folders: FolderListItem[];
      stale: string | null;
    };

/** A problem with a folder change, shown above the meeting pane until dismissed. */
interface FolderNotice {
  title: string;
  text: string;
}

/** What the right-hand pane shows. */
type View = "detail" | "start" | "meeting" | "settings" | "first-run";

const noop = () => {};

/** What "Quit Earshot" says during a meeting. */
const QUIT_COPY = {
  recording: {
    title: "Quit while recording?",
    body: "Earshot stops the recording, saves it and quits. The final transcript and summary are not made now; you can start them from the meeting later.",
    keep: "Keep recording",
    quit: "Stop and quit",
  },
  finishing: {
    title: "Quit before the summary is ready?",
    body: "The recording is saved. The final transcript and summary stop here; you can start them from the meeting later.",
    keep: "Keep working",
    quit: "Quit",
  },
} as const;

/** Events after which the meeting list is read again. */
const RELOAD_ON: MeetingEvent["type"][] = ["Started", "Ended", "Summary"];

/** Why a meeting that ended without ever recording did not start: its result's own words when it
 * has any, else fixed ones. */
function neverRecordedText(result: SummaryEvent): string {
  return "message" in result ? result.message : NEVER_RECORDED_COPY;
}

/** What the start bar says of a start that came to nothing with no reason given. */
const NEVER_RECORDED_COPY = "The meeting ended before it began recording. Start it again.";

/** `counts` with one more for `id`. */
function countedFor(counts: Record<string, number>, id: string): Record<string, number> {
  return { ...counts, [id]: (counts[id] ?? 0) + 1 };
}

/** The app window: meeting list and the selected meeting or the meeting screen. */
export function AppShell({
  timer = realTimer,
  now = timer.now,
  notice,
  onOpenSettings = noop,
  onNameVoices = noop,
}: AppShellProps) {
  // Holds a tabster reference for the life of the window. Tabster (Fluent's focus and modal
  // library) is reference-counted by the components that use it and is disposed when the last
  // one unmounts, without undoing the aria-hidden its open modal put on the page. Deleting a
  // meeting unmounts the whole meeting view, its confirmation dialog included, so without
  // this the page stayed hidden from screen readers after a delete.
  const { findFirstFocusable } = useFocusFinders();
  const styles = useStyles();
  const [sidebarWidth, setSidebarWidth] = useSidebarWidth();
  const ipc = useIpc();
  const [load, setLoad] = useState<Load>({ status: "loading" });
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [view, setView] = useState<View>("detail");
  // Whether the app has said if the first-run wizard shows, so the meeting list does not flash
  // up before it.
  const [firstRunKnown, setFirstRunKnown] = useState(false);
  const [settingsSection, setSettingsSection] = useState<SettingsSection | undefined>(undefined);
  const [setupFromSettings, setSetupFromSettings] = useState(false);
  // The wizard ended with no transcription model: said once it is gone, until dismissed.
  const [noModelNote, setNoModelNote] = useState(false);
  // The damaged-items banner (T14.65) and whether its Details dialog is open.
  const [damageShown, setDamageShown] = useDamageBanner(ipc);
  const [damageDetails, setDamageDetails] = useState(false);
  // Details hands focus back to the banner's Details button; when the banner went while it was
  // open (a Repair healed everything), that target is gone, so focus goes where it goes after
  // any bar (A6 of the T14.65 review).
  const [damageClosedBannerGone, setDamageClosedBannerGone] = useState(false);
  const closeDamageDetails = () => {
    setDamageDetails(false);
    if (!damageShown) setDamageClosedBannerGone(true);
  };
  const focusAfterBarRef = useRef<() => void>(() => {});
  useEffect(() => {
    if (!damageClosedBannerGone) return;
    setDamageClosedBannerGone(false);
    // Focus is still on the closing dialog's button (it unmounts after this), or already lost.
    const active = document.activeElement;
    if (active === null || active === document.body || active.closest('[role="dialog"]') !== null) {
      focusAfterBarRef.current();
    }
  }, [damageClosedBannerGone]);
  const [compact, setCompact] = useState(false);
  const [stopping, setStopping] = useState(false);
  const [stopError, setStopError] = useState<string | null>(null);
  // Re-transcribe or Re-summarise asked for on the finished meeting's page (T9.23).
  const [retrying, setRetrying] = useState(false);
  const [retryError, setRetryError] = useState<string | null>(null);
  // The ended meeting whose result the user dismissed (or answered with a job) on its page.
  const [resultDismissed, setResultDismissed] = useState<string | null>(null);
  // Per meeting, how often its final transcript or its summary result arrived, and how often a
  // summary of it was stored: its page, when open, reads it again (and shows a stored summary).
  // Counted for every meeting, not only the one the screen follows: one finishing behind a newer
  // meeting has a page too (T14.15).
  const [detailRefresh, setDetailRefresh] = useState<Record<string, number>>({});
  const [summaryStored, setSummaryStored] = useState<Record<string, number>>({});
  // The meeting the app said it started, until its `Started` event has arrived: the meeting
  // screen shows that it is starting, not the meeting followed before it (T14.15).
  const [startingId, setStartingId] = useState<string | null>(null);
  // The same, written as the events arrive and not on a render: an event can follow the answer
  // before React has drawn.
  const startingRef = useRef<string | null>(null);
  // The meetings whose `Started` the window heard, and why each meeting that ended without one
  // never recorded: an answer to a start can arrive after its meeting's events, and is read
  // against these (a meeting or two per start, for the life of the window).
  const startedIds = useRef(new Set<string>());
  const neverRecorded = useRef(new Map<string, string>());
  // The meetings a Cancel was pressed for, each until its result.
  const [cancellingIds, setCancellingIds] = useState<string[]>([]);
  // Older meetings still finishing behind the newer one the screen follows, oldest first, each
  // until its own result. The meeting screen follows the newer one, so their Cancel is here.
  const [behindIds, setBehindIds] = useState<string[]>([]);
  const addBehind = (id: string) => setBehindIds((ids) => (ids.includes(id) ? ids : [...ids, id]));
  // The last meeting the screen followed, kept across the reset a new start makes.
  const lastMeeting = useRef<{ id: string; finishing: boolean } | null>(null);
  const [startError, setStartError] = useState<string | null>(null);
  // T12.86: the app asks whether to record a call that seems to have started. The app starts the
  // meeting on the answer; the window only shows the question.
  const [callStartAsked, setCallStartAsked] = useState(false);
  // Recordings Earshot was closed during whose audio was saved at this start (T9.18), each told
  // once: the app hands each over one time only, so a result is never dropped.
  const [recovered, setRecovered] = useState<RecoveredRecording[]>([]);
  const [recoveredAsk, setRecoveredAsk] = useState(0);
  const [quitAsked, setQuitAsked] = useState<keyof typeof QUIT_COPY | null>(null);
  const [quitting, setQuitting] = useState(false);
  const [quitError, setQuitError] = useState<string | null>(null);
  const [reload, setReload] = useState(0);
  // Per meeting, how many sync ticks changed it (T12.81): its open page reads it again.
  const [synced, setSynced] = useState<Record<string, number>>({});
  // How many sync passes changed a person (T12.81): names in every meeting resolve through
  // persons, so the open page reads itself again whatever meeting was named.
  const [peopleSynced, setPeopleSynced] = useState(0);
  // The `Ipc` whose sync subscription is in place (or could not be made): the list is first read
  // only after it, so what sync or the start-up removal repair changes before that read is in it,
  // and anything changed after it is heard (T14.49f, subscribe then read).
  const [syncHeardOn, setSyncHeardOn] = useState<Ipc | null>(null);
  const [nameVoices, setNameVoices] = useState(0);
  // The meeting the delete dialog asks about, and why a delete was refused.
  // With what deleting it means now (T12.38), asked before the dialog opens.
  const [deleting, setDeleting] = useState<{ item: MeetingListItem; ask: DeleteAsk } | null>(null);
  const [deleteError, setDeleteError] = useState<string | null>(null);
  // The meeting whose Rename... dialog is open (T12.102).
  const [renaming, setRenaming] = useState<MeetingListItem | null>(null);
  // A delete on its way: the ref refuses a second click before the buttons have re-rendered (the
  // second call would fail on a meeting now gone and report a delete that worked as refused).
  const [deletePending, setDeletePending] = useState(false);
  const deleteRunning = useRef(false);
  // A deleted row took keyboard focus with it: focus moves on once the list is read again.
  const refocusAfterDelete = useRef<string | null>(null);
  const newMeetingButton = useRef<HTMLButtonElement | null>(null);
  // The body of a screen that has no meeting list (Settings, the wizard), while one shows.
  const screenBody = useRef<HTMLDivElement | null>(null);
  const rowButtons = useRef(new Map<string, HTMLButtonElement>());
  // The folder shown: "All meetings" (`null`) each time the app opens, never stored.
  const [selectedFolder, setSelectedFolder] = useState<string | null>(null);
  const [folderEdit, setFolderEdit] = useState<FolderEdit | null>(null);
  // The folder the delete dialog asks about, and the choice in it (keeping the meetings is the
  // default).
  const [deletingFolder, setDeletingFolder] = useState<FolderListItem | null>(null);
  const [deleteFolderMeetings, setDeleteFolderMeetings] = useState(false);
  const [folderDeletePending, setFolderDeletePending] = useState(false);
  const folderDeleteRunning = useRef(false);
  const [folderNotice, setFolderNotice] = useState<FolderNotice | null>(null);
  const folderButtons = useRef(new Map<string, HTMLButtonElement>());
  // Where focus goes once the folders are drawn again: a `folderButtons` key or `meeting:<id>`.
  const focusAfterFolders = useRef<string | null>(null);
  const refresh = useCallback(() => setReload((n) => n + 1), []);
  const search = useMeetingSearch(ipc, timer, reload);
  // Jobs on stored meetings, followed here so an ending is seen whatever meeting is shown.
  const [jobs, setJobs] = useState<Record<string, JobView>>({});
  const jobSeq = useRef(0);
  // A job the user asked to stop (its Cancel, or a Stop and delete) says so until its last event.
  const markJobCancelling = useCallback((id: string, cancelling: boolean) => {
    setJobs((all) => {
      const job = all[id];
      return job === undefined || isTerminal(job.last) ? all : { ...all, [id]: { ...job, cancelling } };
    });
  }, []);
  // What each meeting's work after the meeting is doing, as its events said, until its summary
  // event (T12.76): the list says what runs ("Transcribing...", "Summarising...") for it.
  const [afterWork, setAfterWork] = useState<Record<string, MeetingWork>>({});
  // Whether an update waits for the user (available, downloading or ready): a mark beside Settings.
  const [updateWaiting, setUpdateWaiting] = useState(false);

  useEffect(() => {
    ipc.recoveredRecordings().then(
      (r) => {
        if (r.length === 0) return;
        setRecovered((all) => [...all, ...r]);
        refresh();
      },
      () => {},
    );
  }, [ipc, recoveredAsk, refresh]);

  useEffect(() => {
    let live = true;
    const waiting = (state: string) => state === "Available" || state === "Downloading" || state === "Ready";
    ipc.updateStatus().then(
      (v) => {
        if (live) setUpdateWaiting(waiting(v.phase.state));
      },
      () => {},
    );
    const stop = ipc.onUpdateEvent((e) => {
      if (live) setUpdateWaiting(waiting(e.phase.state));
    });
    return () => {
      live = false;
      void stop.then((f) => f());
    };
  }, [ipc]);

  useEffect(() => {
    let live = true;
    let stop: (() => void) | null = null;
    void ipc
      .onJobEvent((e) => {
        if (!live) return;
        // A re-summary left a writer for the next (T14.66): the meeting's page reads its run
        // record again. Never the job's last event, and it starts no new countdown.
        if (e.type === "SummaryRunChanged") {
          setDetailRefresh((all) => countedFor(all, e.meeting));
          return;
        }
        jobSeq.current += 1;
        const seq = jobSeq.current;
        setJobs((all) => {
          // A continuation that found nothing to go on with (T12.63b): the job goes, quietly.
          if (e.type === "Settled") {
            const { [e.meeting]: _gone, ...rest } = all;
            return rest;
          }
          const kind =
            all[e.meeting]?.job ??
            (e.type === "Failed" || e.type === "Cancelled"
              ? e.job
              : e.type === "Summary" || e.type === "Offloaded"
                ? "Resummarise"
                : "Retranscribe");
          // A cancel pressed holds until the job's last event.
          const cancelling = !isTerminal(e) && all[e.meeting]?.cancelling === true;
          return { ...all, [e.meeting]: { job: kind, last: e, seq, cancelling } };
        });
        if (isTerminal(e)) refresh();
      })
      .then((s) => {
        if (live) stop = s;
        else s();
      });
    return () => {
      live = false;
      stop?.();
    };
  }, [ipc, refresh]);

  // What sync brought (T12.81): the list is read again, and so is each named meeting's page when
  // it is open, so a summary, title or transcript from another computer shows without leaving it.
  useEffect(() => {
    let live = true;
    let stop: (() => void) | null = null;
    void ipc
      .onSyncEvent((e) => {
        if (!live) return;
        refresh();
        if (e.people) setPeopleSynced((n) => n + 1);
        if (e.meetings.length === 0) return;
        setSynced((all) => {
          const next = { ...all };
          for (const id of e.meetings) next[id] = (next[id] ?? 0) + 1;
          return next;
        });
      })
      .then(
        (s) => {
          if (!live) {
            s();
            return;
          }
          stop = s;
          setSyncHeardOn(ipc);
        },
        // A subscription that could not be made never keeps anyone from their meetings.
        () => {
          if (live) setSyncHeardOn(ipc);
        },
      );
    return () => {
      live = false;
      stop?.();
    };
  }, [ipc, refresh]);

  useEffect(() => {
    let current = true;
    // A state that cannot be read never keeps anyone from their meetings.
    const known = (show: boolean) => {
      if (!current) return;
      setFirstRunKnown(true);
      // A meeting the tray or the shortcut already started keeps the window.
      if (show) setView((v) => (v === "detail" ? "first-run" : v));
    };
    ipc.firstRunState().then(
      (s) => known(s.show),
      () => known(false),
    );
    return () => {
      current = false;
    };
  }, [ipc]);

  const goCompact = useCallback(
    (on: boolean) => {
      setCompact(on);
      ipc.setCompact(on).catch(() => setCompact(false));
    },
    [ipc],
  );

  const liveMeetingId = useRef<string | null>(null);
  const live = useLiveMeeting(ipc, timer, (event) => {
    if (RELOAD_ON.includes(event.type)) setReload((n) => n + 1);
    if (event.type === "Started") {
      const older = lastMeeting.current;
      if (older !== null && older.finishing && older.id !== event.meeting) addBehind(older.id);
      lastMeeting.current = { id: event.meeting, finishing: false };
      setSelectedId(event.meeting);
      // Also a meeting the tray or the shortcut started.
      setView("meeting");
      setStartError(null);
      startedIds.current.add(event.meeting);
      startingRef.current = null;
      setStartingId(null);
      setCallStartAsked(false);
    }
    // A meeting that ends without ever having sent `Started` never recorded: the app answered
    // its start and then it failed (T14.15). Its result says why; kept in case the answer to its
    // start arrives after it.
    if (event.type === "Summary" && !startedIds.current.has(event.meeting)) {
      neverRecorded.current.set(event.meeting, neverRecordedText(event.result));
    }
    // The start the window is waiting on is over: nothing is starting any more, and the meeting
    // screen, which has nothing to show for it, gives way to the meeting pages.
    if ((event.type === "Summary" || event.type === "Ended") && event.meeting === startingRef.current) {
      startingRef.current = null;
      setStartingId(null);
      setView((v) => (v === "meeting" ? "detail" : v));
      if (event.type === "Summary") {
        neverRecorded.current.delete(event.meeting);
        setStartError(neverRecordedText(event.result));
      }
    }
    // Followed here, not on a render: an end and the next start can arrive before React draws.
    if (event.type === "Ended" && lastMeeting.current?.id === event.meeting) {
      lastMeeting.current = { id: event.meeting, finishing: true };
    } else if (event.type === "Ended" && lastMeeting.current !== null) {
      // A newer meeting's start overtook this end (the driver frees the next start just before
      // sending it): this meeting finishes behind the newer one until its result.
      addBehind(event.meeting);
    }
    if (event.type === "Summary" && lastMeeting.current?.id === event.meeting) {
      lastMeeting.current = { id: event.meeting, finishing: false };
    }
    // An older meeting's end says nothing about the stop button of this one.
    if (event.type === "Ended" && event.meeting === liveMeetingId.current) setStopping(false);
    // A meeting's page reads it again when its finishing stored something, whichever meeting the
    // screen follows: an older one finishing behind a newer one has its page too (T14.15).
    if (event.type === "PostProgress" && event.step.kind === "Stored") {
      setDetailRefresh((all) => countedFor(all, event.meeting));
    }
    // A meeting's summary left a writer for the next (T14.66): its page reads the run record.
    if (event.type === "SummaryRunChanged") {
      setDetailRefresh((all) => countedFor(all, event.meeting));
    }
    if (event.type === "Summary") {
      setDetailRefresh((all) => countedFor(all, event.meeting));
      if (event.result.kind === "Stored") setSummaryStored((all) => countedFor(all, event.meeting));
    }
    if (event.type === "PostProgress") {
      const work = workOfStep(event.step);
      setAfterWork((all) => (all[event.meeting] === work ? all : { ...all, [event.meeting]: work }));
    }
    if (event.type === "Summary") {
      setAfterWork(({ [event.meeting]: _done, ...rest }) => rest);
      setBehindIds((ids) => ids.filter((id) => id !== event.meeting));
      setCancellingIds((ids) => ids.filter((id) => id !== event.meeting));
    }
  }, (snapshot) => {
    // A window that loaded mid-meeting (T14.51): the meeting it follows and those finishing behind
    // it, as their events would have left this window. Events heard since apply after this.
    const followed = snapshot.followed;
    for (const b of snapshot.behind) {
      // It recorded: its result is not a start that failed (`neverRecorded`).
      startedIds.current.add(b.meeting);
      addBehind(b.meeting);
      if (b.progress !== null) {
        const work = workOfStep(b.progress.step);
        setAfterWork((all) => ({ ...all, [b.meeting]: work }));
      }
    }
    if (followed !== null) {
      startedIds.current.add(followed.meeting);
      lastMeeting.current = { id: followed.meeting, finishing: followed.ended !== null };
      setSelectedId(followed.meeting);
      if (followed.progress !== null) {
        const work = workOfStep(followed.progress.step);
        setAfterWork((all) => ({ ...all, [followed.meeting]: work }));
      }
      // A recording keeps the window, as its `Started` does; one finishing shows its own page,
      // the view the window opens on. A start still under way is shown by its `Started`, which
      // has not gone out yet: the snapshot has nothing of it.
      if (followed.ended === null) setView("meeting");
    }
  });
  const meeting = live.meeting;
  liveMeetingId.current = meeting?.meetingId ?? null;
  // What a row says runs (T12.76): a job on the meeting, else the step its work after the meeting
  // was last heard at, only while the list says that work runs or waits (a meeting's turn can
  // start after the list was read).
  const workOf = (m: MeetingListItem): MeetingWork | undefined => {
    const job = jobs[m.id];
    if (job !== undefined && !isTerminal(job.last)) {
      if (job.job === "Resummarise") return "Summarising";
      // A re-transcription says which step it is at; before its first step it transcribes.
      return job.last?.type === "Progress" ? workOfStep(job.last.step) : "Transcribing";
    }
    return m.state === "Processing" || m.state === "Waiting" ? afterWork[m.id] : undefined;
  };
  const recording = meeting !== null && meeting.phase === "recording";
  // The app has answered a start whose first event is still on its way: the meeting the screen
  // followed until now is not the one being shown.
  const starting = startingId !== null && meeting?.meetingId !== startingId;
  // The list groups by day: it renders when the day changes, never on a clock tick (T9.24).
  const today = useLocalDay(timer, now);

  // The native title bar follows the theme chosen in Settings. A title bar that stays on the
  // system's colours changes nothing else, so a refusal is not worth a banner.
  const { choice: themeChoice } = useThemeChoice();
  useEffect(() => {
    ipc.setWindowTheme(themeChoice === "system" ? null : themeChoice).catch(noop);
  }, [ipc, themeChoice]);

  const syncHeard = syncHeardOn === ipc;
  useEffect(() => {
    if (!syncHeard) return;
    let current = true;
    Promise.all([ipc.listMeetings(), ipc.listFolders()]).then(
      ([{ meetings }, folders]) => {
        if (!current) return;
        // Rows that say what they said before stay the objects they were, and a read that
        // changed nothing changes no state: the rows are memoised on them (T9.24), and the list
        // is read again after every sync pass (T14.16).
        setLoad((was) => {
          if (was.status !== "loaded") return { status: "loaded", meetings, folders, stale: null };
          const keptMeetings = keepUnchanged(was.meetings, meetings);
          const keptFolders = keepUnchanged(was.folders, folders);
          return keptMeetings === was.meetings &&
            keptFolders === was.folders &&
            was.stale === null
            ? was
            : { status: "loaded", meetings: keptMeetings, folders: keptFolders, stale: null };
        });
        setSelectedId((sel) =>
          sel !== null && meetings.some((m) => m.id === sel) ? sel : (meetings[0]?.id ?? null),
        );
        // A folder deleted (here or by another device) shows "All meetings" again.
        setSelectedFolder((f) => (f !== null && folders.some((x) => x.id === f) ? f : null));
      },
      (error: unknown) => {
        if (!current) return;
        if (error instanceof IpcFailure && error.error.kind === NEWER_DATA_KIND) {
          setLoad({ status: "newer" });
          return;
        }
        if (error instanceof IpcFailure && error.error.kind === DATA_FOLDER_KIND) {
          setLoad({ status: "dataFolder", message: error.error.message });
          return;
        }
        // The last list read stays, with the meeting that is open (T14.16); only a first read
        // that failed has nothing to keep.
        const message = errorText(error);
        setLoad((was) => (was.status === "loaded" ? { ...was, stale: message } : { status: "failed", message }));
      },
    );
    return () => {
      current = false;
    };
  }, [ipc, reload, syncHeard]);

  // The compact card is for recording only: once the recording ends, the full window
  // returns to show the progress and the summary.
  useEffect(() => {
    if (compact && meeting?.phase !== "recording") goCompact(false);
  }, [compact, meeting?.phase, goCompact]);

  // Once the recording ends, whoever was watching it sees the meeting's own page: its draft
  // transcript at once, how its finishing goes at the top, then its summary (T12.28).
  // Not while the next meeting starts: the ended one is then the meeting before it.
  const endedId = meeting !== null && !starting && meeting.phase !== "recording" ? meeting.meetingId : null;
  useEffect(() => {
    if (view !== "meeting" || endedId === null) return;
    setSelectedId(endedId);
    setView("detail");
  }, [view, endedId]);

  const meetings = load.status === "loaded" ? load.meetings : [];
  const folders = load.status === "loaded" ? load.folders : [];
  const visible = meetingsInFolder(meetings, selectedFolder);
  const selected = meetings.find((m) => m.id === selectedId) ?? null;
  const groups = groupByDay(visible, today);

  // A closed group opens when it gets a meeting it did not hold (a new recording, one moved into
  // the folder shown) or when the meeting shown moves into it (T12.103); the first list read and
  // the first meeting shown open nothing, so groups closed before a restart stay closed.
  const collapsedGroups = useCollapsedGroups();
  const groupSeen = useRef<{ ids: Set<string>; selected: string | null } | null>(null);
  useEffect(() => {
    if (load.status !== "loaded") return;
    const seen = groupSeen.current;
    groupSeen.current = { ids: new Set(visible.map((m) => m.id)), selected: selectedId };
    if (seen === null) return;
    for (const g of groups) {
      if (!collapsedGroups.collapsed.has(g.key)) continue;
      const gotNew = g.meetings.some((m) => !seen.ids.has(m.id));
      const holdsShown =
        selectedId !== null &&
        seen.selected !== null &&
        selectedId !== seen.selected &&
        g.meetings.some((m) => m.id === selectedId);
      if (gotNew || holdsShown) collapsedGroups.open(g.key);
    }
  });

  // A deleted row, or one moved out of the folder shown, took keyboard focus with it.
  useEffect(() => {
    const gone = refocusAfterDelete.current;
    if (gone === null || load.status !== "loaded" || visible.some((m) => m.id === gone)) return;
    refocusAfterDelete.current = null;
    const row = selectedId !== null ? rowButtons.current.get(selectedId) : undefined;
    (row ?? newMeetingButton.current)?.focus();
  });

  // After a folder input closes or a folder is deleted, focus goes where it makes sense.
  useEffect(() => {
    const target = focusAfterFolders.current;
    if (target === null) return;
    const el = target.startsWith("meeting:")
      ? rowButtons.current.get(target.slice("meeting:".length))
      : (folderButtons.current.get(target) ??
        (target === ALL_MEETINGS_KEY ? folderButtons.current.get(NEW_FOLDER_KEY) : undefined));
    if (el === undefined) return;
    focusAfterFolders.current = null;
    el.focus();
  });

  // Only a recording meeting keeps the next one out; one that is finishing goes on behind it.
  const newMeeting = () => setView(meeting?.phase === "recording" ? "meeting" : "start");
  // The meeting followed until now is left as it is until the new one's `Started` replaces it: a
  // start that fails must not take the previous meeting's progress and its Cancel away (T14.15).
  const start = async (mode: CaptureMode, title: string | null, keepLocal: boolean) => {
    setRetryError(null);
    setStopError(null);
    setStartError(null);
    let id: string;
    try {
      id = await ipc.startMeeting(mode, title, keepLocal);
    } catch (e: unknown) {
      // Said by the window, not by the new-meeting screen: its checks can take a while, and
      // the user may be anywhere by now.
      setStartError(errorText(e));
      throw e;
    }
    // Its result arrived before this answer and it never recorded: a start that failed, said as
    // one, with the new-meeting screen usable again.
    const never = neverRecorded.current.get(id);
    if (never !== undefined) {
      neverRecorded.current.delete(id);
      setStartError(never);
      throw new Error(never);
    }
    // `Started` shows the meeting and may arrive before or after this answer; until it has, the
    // meeting screen says it is starting. `startedIds` is written when the event arrives, not
    // on a render, so it is current here.
    if (!startedIds.current.has(id)) {
      startingRef.current = id;
      setStartingId(id);
    }
    setSelectedId(id);
    setView("meeting");
  };
  const stop = () => {
    setStopping(true);
    setStopError(null);
    ipc.stopMeeting().catch((e: unknown) => {
      setStopping(false);
      setStopError(errorText(e));
    });
  };
  const cancelFinishing = (id: string) => {
    setCancellingIds((ids) => (ids.includes(id) ? ids : [...ids, id]));
    setStopError(null);
    ipc.cancelFinishing(id).catch((e: unknown) => {
      setCancellingIds((ids) => ids.filter((i) => i !== id));
      setStopError(errorText(e));
    });
  };
  // Only a recording meeting has its own screen; one that has ended shows its page.
  const select = (id: string) => {
    setSelectedId(id);
    setView(meeting !== null && meeting.meetingId === id && recording ? "meeting" : "detail");
  };
  const open = (id: string) => {
    setSelectedId(id);
    setView("detail");
  };
  // What a row of the meeting list does, read when it is used: the rows get one object that
  // never changes, so a landed line or a clock tick renders none of them (T9.24).
  const rowLatest = useRef<Omit<RowHandlers, "rowRef"> | null>(null);
  const rowHandlers = useMemo<RowHandlers>(
    () => ({
      select: (id) => rowLatest.current?.select(id),
      remove: (item) => rowLatest.current?.remove(item),
      move: (item, folder) => rowLatest.current?.move(item, folder),
      newFolderFor: (item) => rowLatest.current?.newFolderFor(item),
      rename: (item) => rowLatest.current?.rename(item),
      // Refs attach before the layout effect below runs; this one only touches a ref.
      rowRef: (id, el) => {
        if (el) rowButtons.current.set(id, el);
        else rowButtons.current.delete(id);
      },
    }),
    [],
  );
  // What the open meeting's page does, read when it is used: the page gets one object that never
  // changes, so a live meeting's events do not render it (T14.51).
  const detailLatest = useRef<DetailHandlers | null>(null);
  const detailHandlers = useMemo<DetailHandlers>(
    () => ({
      onChanged: () => detailLatest.current?.onChanged(),
      onJobStarted: (id, job) => detailLatest.current?.onJobStarted(id, job),
      onJobDismissed: (id) => detailLatest.current?.onJobDismissed(id),
      onJobCancel: (id) => detailLatest.current?.onJobCancel(id),
      onManagePeople: () => detailLatest.current?.onManagePeople(),
    }),
    [],
  );
  useLayoutEffect(() => {
    detailLatest.current = {
      onChanged: refresh,
      onJobStarted: (id, job) => {
        jobSeq.current += 1;
        const seq = jobSeq.current;
        setJobs((all) => ({ ...all, [id]: { job, last: null, seq } }));
      },
      onJobDismissed: (id) =>
        setJobs((all) => {
          const { [id]: _, ...rest } = all;
          return rest;
        }),
      onJobCancel: (id) => {
        markJobCancelling(id, true);
        // The job's last event says how it ended; a cancel that could not be sent leaves it running.
        ipc.cancelJob(id).catch(() => markJobCancelling(id, false));
      },
      onManagePeople: () => {
        setSettingsSection("People");
        setView("settings");
        onOpenSettings();
      },
    };
  });
  // The ended meeting's status handlers, read when used (`endedStatus`).
  const statusLatest = useRef<{
    cancelFinishing: (id: string) => void;
    startAfterMeetingJob: (id: string, job: JobKind) => Promise<void>;
  }>({ cancelFinishing: noop, startAfterMeetingJob: async () => {} });
  useLayoutEffect(() => {
    rowLatest.current = {
      select,
      remove: (item) => void askDelete(item),
      move: (item, folder) => void moveMeeting(item, folder),
      newFolderFor: (item) => setFolderEdit({ kind: "new", moveMeeting: item.id }),
      rename: (item) => setRenaming(item),
    };
  });
  // A result can outlast its meeting: reading the list again takes the result away too.
  const pickResult = (id: string) => {
    if (meetings.some((m) => m.id === id)) select(id);
    else refresh();
  };
  // The job starts here and the meeting's page shows its progress, as its own buttons do.
  const startAfterMeetingJob = async (id: string, job: JobKind) => {
    setRetrying(true);
    setRetryError(null);
    try {
      if (job === "Retranscribe") await ipc.retranscribe(id);
      else await ipc.resummarise(id);
      jobSeq.current += 1;
      const seq = jobSeq.current;
      setJobs((all) => ({ ...all, [id]: { job, last: null, seq } }));
      // The job's own notice on the page takes over from the result.
      setResultDismissed(id);
      open(id);
    } catch (e: unknown) {
      setRetryError(errorText(e));
    } finally {
      setRetrying(false);
    }
  };
  const openNames = (id: string) => {
    open(id);
    setNameVoices((n) => n + 1);
    onNameVoices(id);
  };
  // What deleting it means now decides the question; when that cannot be read, the plain question,
  // and the deletion itself says what stands in its way.
  const askDelete = async (item: MeetingListItem) => {
    let ask: DeleteAsk = "Free";
    try {
      ask = await ipc.meetingDeletion(item.id);
    } catch {
      // The plain question.
    }
    setDeleting({ item, ask });
  };
  const confirmDelete = async (item: MeetingListItem, ask: DeleteAsk) => {
    if (deleteRunning.current) return;
    deleteRunning.current = true;
    setDeletePending(true);
    // A Stop and delete cancels the meeting's job first: its notice says it is stopping.
    const stopsJob = ask === "Retranscribing" || ask === "Resummarising";
    if (stopsJob) markJobCancelling(item.id, true);
    try {
      // Only the question a T10.8t case showed carries its agreement (T10.8t review): the plain
      // question shown when the ask could not be read never deletes a stuck meeting.
      await ipc.deleteMeeting(item.id, stopsWork(ask), isStuck(ask));
      setDeleting(null);
      setDeleteError(null);
      refocusAfterDelete.current = item.id;
      setSelectedId((sel) => (sel === item.id ? null : sel));
      // The finished meeting's own screen has nothing left to show.
      if (meeting?.meetingId === item.id) {
        live.reset();
        setView((v) => (v === "meeting" ? "detail" : v));
      }
      refresh();
    } catch (e) {
      // Only a deletion still waiting for the cancelled job (`meeting_stopping`) leaves it stopping;
      // any other refusal stopped nothing.
      const stillStopping = e instanceof IpcFailure && e.error.kind === "meeting_stopping";
      if (stopsJob && !stillStopping) markJobCancelling(item.id, false);
      setDeleting(null);
      setDeleteError(failureText(e));
    } finally {
      deleteRunning.current = false;
      setDeletePending(false);
    }
  };

  const submitFolderName = async (name: string): Promise<string | null> => {
    const edit = folderEdit;
    if (edit === null) return null;
    try {
      if (edit.kind === "new") {
        const id = await ipc.createFolder(name);
        if (edit.moveMeeting !== null) {
          try {
            await ipc.moveToFolder(edit.moveMeeting, id);
          } catch (e) {
            setFolderNotice({ title: "The meeting was not moved", text: failureText(e) });
          }
        }
        focusAfterFolders.current = id;
      } else {
        await ipc.renameFolder(edit.folder.id, name);
        focusAfterFolders.current = edit.folder.id;
      }
      setFolderEdit(null);
      refresh();
      return null;
    } catch (e) {
      return failureText(e);
    }
  };
  const cancelFolderEdit = () => {
    const edit = folderEdit;
    if (edit !== null) {
      focusAfterFolders.current =
        edit.kind === "rename"
          ? edit.folder.id
          : edit.moveMeeting !== null
            ? `meeting:${edit.moveMeeting}`
            : NEW_FOLDER_KEY;
    }
    setFolderEdit(null);
  };
  const moveMeeting = async (item: MeetingListItem, folder: string | null) => {
    try {
      await ipc.moveToFolder(item.id, folder);
      if (selectedFolder !== null && folder !== selectedFolder) refocusAfterDelete.current = item.id;
      refresh();
    } catch (e) {
      setFolderNotice({ title: "The meeting was not moved", text: failureText(e) });
    }
  };
  const askDeleteFolder = (folder: FolderListItem) => {
    setDeleteFolderMeetings(false);
    setDeletingFolder(folder);
  };
  const confirmDeleteFolder = async (folder: FolderListItem) => {
    if (folderDeleteRunning.current) return;
    folderDeleteRunning.current = true;
    setFolderDeletePending(true);
    try {
      const done = deleteFolderMeetings
        ? await ipc.deleteFolderWithMeetings(folder.id)
        : await ipc.deleteFolderKeepingMeetings(folder.id);
      setDeletingFolder(null);
      const left = folderDeletionCopy(done);
      setFolderNotice(left === null ? null : { title: "The folder was not deleted", text: left });
      if (done.folder_deleted) {
        setSelectedFolder((f) => (f === folder.id ? null : f));
        focusAfterFolders.current = ALL_MEETINGS_KEY;
      }
      refresh();
    } catch (e) {
      setDeletingFolder(null);
      setFolderNotice({ title: "The folder was not deleted", text: failureText(e) });
    } finally {
      folderDeleteRunning.current = false;
      setFolderDeletePending(false);
    }
  };
  const deleteAsked = deleteQuestion(deleting?.ask ?? "Free");
  const deletingCount =
    deletingFolder === null ? 0 : meetings.filter((m) => m.folder_id === deletingFolder.id).length;

  // What the tray, the shortcut and notifications ask of the window. The latest handlers are
  // read through a ref so the subscription lasts the window's life.
  const askRecovered = () => setRecoveredAsk((n) => n + 1);
  const shellHandlers = useRef({ open, openNames, goCompact, askRecovered });
  shellHandlers.current = { open, openNames, goCompact, askRecovered };
  useEffect(() => {
    let current = true;
    let stopListening: (() => void) | null = null;
    void ipc
      .onShellEvent((e) => {
        if (!current) return;
        const h = shellHandlers.current;
        switch (e.type) {
          case "OpenMeeting":
            h.goCompact(false);
            (e.name_voices ? h.openNames : h.open)(e.meeting);
            break;
          case "QuitAsked":
            h.goCompact(false);
            setQuitError(null);
            setQuitAsked(e.recording ? "recording" : "finishing");
            break;
          case "RecordingsRecovered":
            h.askRecovered();
            break;
          case "StartFailed":
            // Said wherever the user is (T14.15): no screen is left for it, so nothing typed in
            // Settings, the wizard or the new-meeting screen is lost.
            setStartError(e.message);
            break;
          case "CallStartOffer":
            setCallStartAsked(e.open);
            break;
        }
      })
      .then((s) => {
        if (current) stopListening = s;
        else s();
      });
    return () => {
      current = false;
      stopListening?.();
    };
  }, [ipc]);

  const quit = () => {
    setQuitting(true);
    setQuitError(null);
    ipc.quitApp().catch((e: unknown) => {
      setQuitting(false);
      setQuitError(errorText(e));
    });
  };
  const quitDialog = quitAsked !== null && (
    <Dialog open modalType="alert">
      <DialogSurface>
        <DialogBody>
          <DialogTitle>{QUIT_COPY[quitAsked].title}</DialogTitle>
          <DialogContent>
            {quitting ? <Spinner label="Saving and quitting" /> : QUIT_COPY[quitAsked].body}
            {quitError !== null && (
              <MessageBar intent="error">
                <MessageBarBody>{quitError}</MessageBarBody>
              </MessageBar>
            )}
          </DialogContent>
          <DialogActions>
            <Button appearance="secondary" disabled={quitting} onClick={() => setQuitAsked(null)}>
              {QUIT_COPY[quitAsked].keep}
            </Button>
            <Button appearance="primary" disabled={quitting} onClick={quit}>
              {QUIT_COPY[quitAsked].quit}
            </Button>
          </DialogActions>
        </DialogBody>
      </DialogSurface>
    </Dialog>
  );

  // The question closes on the press whatever the answer does: a failed or refused answer
  // starts nothing, and the app asks again at the next call.
  const answerCallStart = (start: boolean) => {
    setCallStartAsked(false);
    ipc.answerCallStart(start).catch(() => {});
  };
  const callStartBar = callStartAsked && (
    <MessageBar intent="info" role="status">
      <MessageBarBody>
        <MessageBarTitle>A call seems to have started.</MessageBarTitle>
        Do you want Earshot to record it?
      </MessageBarBody>
      <MessageBarActions>
        <Button size="small" appearance="primary" onClick={() => answerCallStart(true)}>
          Start recording
        </Button>
        <Button size="small" appearance="transparent" onClick={() => answerCallStart(false)}>
          Not now
        </Button>
      </MessageBarActions>
    </MessageBar>
  );

  // Only the offer closes: the recording goes on, so a failure here costs nothing.
  const keepRecording = () => {
    live.closeCallEndOffer();
    ipc.keepRecording().catch(() => {});
  };

  // The meeting that has ended, and how it finishes for its own page (T12.28). The element is
  // made again only when something it shows changes: the open page is memoised, and a live event
  // must not render it (T14.51). Its handlers are read through a ref when used.
  statusLatest.current = { cancelFinishing, startAfterMeetingJob };
  const endedMeeting = meeting !== null && meeting.phase !== "recording" ? meeting : null;
  const endedCancelling = endedMeeting !== null && cancellingIds.includes(endedMeeting.meetingId);
  const dismissBanner = live.dismissBanner;
  const endedStatus = useMemo(
    () =>
      endedMeeting === null ? null : (
        <MeetingStatus
          meeting={endedMeeting}
          onDismissBanner={dismissBanner}
          onCancel={() => statusLatest.current.cancelFinishing(endedMeeting.meetingId)}
          cancelling={endedCancelling}
          onRetranscribe={(id) => void statusLatest.current.startAfterMeetingJob(id, "Retranscribe")}
          onResummarise={(id) => void statusLatest.current.startAfterMeetingJob(id, "Resummarise")}
          onDismissResult={() => {
            setResultDismissed(endedMeeting.meetingId);
            setRetryError(null);
          }}
          showResult={resultDismissed !== endedMeeting.meetingId}
          retrying={retrying}
          retryError={retryError}
        />
      ),
    [endedMeeting, endedCancelling, dismissBanner, resultDismissed, retrying, retryError],
  );

  if (compact && meeting !== null && meeting.phase === "recording") {
    return (
      <CompactCard
        meeting={meeting}
        timer={timer}
        levels={live.levels}
        onStop={stop}
        onExpand={() => goCompact(false)}
        onKeepRecording={keepRecording}
        stopping={stopping}
        stopError={stopError}
      />
    );
  }

  if (!firstRunKnown) return quitDialog || null;

  // Where focus goes when an error bar that held it goes away (its Dismiss, or a Try again that
  // worked): back to the screen under the bar, by one rule for every such bar. With the meeting
  // list on screen that is the row of the meeting shown, else New meeting, as after a delete;
  // never the page's own first control, which while recording is Stop. On a screen without the
  // list (Settings, the wizard) it is that screen's first control.
  const focusAfterBar = () => {
    const body = screenBody.current;
    if (body !== null) {
      findFirstFocusable(body)?.focus();
      return;
    }
    const row = selectedId !== null ? rowButtons.current.get(selectedId) : undefined;
    (row ?? newMeetingButton.current)?.focus();
  };

  focusAfterBarRef.current = focusAfterBar;

  // Why a meeting could not start, on every screen (T14.15): a start from the tray or the
  // shortcut fails wherever the user is, and one from the window can fail after they left the
  // new-meeting screen.
  const startErrorBar = startError !== null && (
    <ErrorBar
      title="The meeting could not start"
      onGoneWithFocus={focusAfterBar}
      actions={
        <Button size="small" appearance="transparent" onClick={() => setStartError(null)}>
          Dismiss
        </Button>
      }
    >
      {startError}
    </ErrorBar>
  );

  // Damaged items (T14.65): one banner on every view while the last scan found any, and its
  // Details dialog, which lives here so it outlives the view it was opened from.
  const damageBar = damageShown && (
    <DamageBanner
      onDetails={() => setDamageDetails(true)}
      onDismiss={() => {
        setDamageShown(false);
        ipc.dismissDamageBanner().catch(() => {});
      }}
      onGoneWithFocus={focusAfterBar}
    />
  );
  const damageDialog = <DamagedDetails ipc={ipc} open={damageDetails} onClose={closeDamageDetails} />;

  if (view === "first-run") {
    return (
      <div className={styles.wizardFrame}>
        {damageBar}
        {startErrorBar}
        {callStartBar}
        <div ref={screenBody} className={styles.wizardBody}>
          <FirstRunWizard
            onDone={(noModel) => {
              refresh();
              setNoModelNote(noModel);
              setView(setupFromSettings ? "settings" : recording ? "meeting" : "detail");
            }}
          />
        </div>
        {quitDialog}
        {damageDialog}
      </div>
    );
  }

  const noModelBar = noModelNote && (
    <MessageBar intent="warning">
      <MessageBarBody>{NO_MODEL_NOTE}</MessageBarBody>
      <MessageBarActions>
        <Button size="small" appearance="transparent" onClick={() => setNoModelNote(false)}>
          Dismiss
        </Button>
      </MessageBarActions>
    </MessageBar>
  );

  if (view === "settings") {
    const settings = (
      <SettingsView
        initialSection={settingsSection}
        timer={timer}
        onBack={() => setView(recording ? "meeting" : "detail")}
        onOpenSetup={() => {
          setSetupFromSettings(true);
          setSettingsSection("General");
          setView("first-run");
        }}
      />
    );
    // One frame whether or not a bar shows: a bar that comes or goes must not remount Settings
    // and lose what is typed there.
    return (
      <div className={styles.wizardFrame}>
        {noModelBar}
        {damageBar}
        {startErrorBar}
        <div ref={screenBody} className={styles.wizardBody}>
          {settings}
        </div>
        {quitDialog}
        {damageDialog}
      </div>
    );
  }

  if (load.status === "newer") {
    return (
      <>
        <NewerDataScreen
          onCheckForUpdates={() => {
            setSettingsSection("General");
            setView("settings");
            onOpenSettings();
          }}
        />
        {quitDialog}
      </>
    );
  }

  if (load.status === "dataFolder") {
    return (
      <>
        <DataFolderScreen message={load.message} onTryAgain={() => ipc.restartApp()} />
        {quitDialog}
      </>
    );
  }

  const showMeeting = view === "meeting";
  // The meeting that has ended, for its own page: how its finishing goes and what came of it.
  const ended =
    endedMeeting !== null
      ? { id: endedMeeting.meetingId, finishing: endedMeeting.summary === null, status: endedStatus }
      : null;
  return (
    <div className={styles.root}>
      {quitDialog}
      {damageDialog}
      <nav className={styles.pane} style={{ width: `${sidebarWidth}px` }} aria-label="Meetings and settings">
        <div className={styles.paneTop}>
          <Button
            ref={newMeetingButton}
            appearance="primary"
            className={styles.fullWidth}
            onClick={newMeeting}
          >
            New meeting
          </Button>
          {/* Nothing to search on a computer with no meetings yet. */}
          {(load.status !== "loaded" || meetings.length > 0 || search.query !== "") && (
            <MeetingSearchBox query={search.query} onChange={search.setQuery} />
          )}
        </div>
        <div className={styles.listArea}>
          {search.active && (
            <MeetingSearchResults
              search={search}
              selectedId={view === "start" ? null : selectedId}
              onPick={pickResult}
            />
          )}
          {!search.active && load.status === "loaded" && (meetings.length > 0 || folders.length > 0) && (
            <FolderGroup
              folders={folders}
              selected={selectedFolder}
              onSelect={setSelectedFolder}
              edit={folderEdit}
              onNewFolder={() => setFolderEdit({ kind: "new", moveMeeting: null })}
              onRename={(folder) => setFolderEdit({ kind: "rename", folder })}
              onDelete={askDeleteFolder}
              onSubmitName={submitFolderName}
              onCancelEdit={cancelFolderEdit}
              buttonRef={(key, el) => {
                if (el) folderButtons.current.set(key, el);
                else folderButtons.current.delete(key);
              }}
            />
          )}
          {!search.active && selectedFolder !== null && visible.length === 0 && (
            <Caption1 className={styles.emptyFolder}>No meetings in this folder.</Caption1>
          )}
          {!search.active && visible.length > 0 && (
            <ul className={styles.list} aria-label="Meetings">
              {groups.map((group) => (
                <MeetingGroup
                  key={group.key}
                  group={group}
                  open={!collapsedGroups.collapsed.has(group.key)}
                  onToggle={() => collapsedGroups.toggle(group.key)}
                  selectedId={view === "start" ? null : selectedId}
                  folders={folders}
                  handlers={rowHandlers}
                  workOf={workOf}
                />
              ))}
            </ul>
          )}
        </div>
        <div className={styles.paneBottom}>
          <Button
            appearance="subtle"
            className={styles.settings}
            aria-label={updateWaiting ? "Settings, update available" : undefined}
            onClick={() => {
              setSettingsSection(undefined);
              setView("settings");
              onOpenSettings();
            }}
          >
            Settings
            {updateWaiting && <span aria-hidden="true" data-testid="update-mark" className={styles.updateMark} />}
          </Button>
        </div>
      </nav>
      <SidebarSplitter width={sidebarWidth} onWidth={setSidebarWidth} />
      <main className={styles.detail}>
        {notice !== undefined && (
          <Badge appearance="tint" color="informative" className={styles.notice}>
            {notice}
          </Badge>
        )}
        {noModelBar}
        {damageBar}
        {recovered.length > 0 && (
          <MessageBar intent="info">
            <MessageBarBody>
              <MessageBarTitle>{RECOVERED_TITLE}</MessageBarTitle>
              {recoveredText(recovered[0].saved_ms)}
            </MessageBarBody>
            <MessageBarActions>
              <Button
                size="small"
                onClick={() => {
                  open(recovered[0].meeting);
                  setRecovered((all) => all.slice(1));
                }}
              >
                Open meeting
              </Button>
              <Button size="small" appearance="transparent" onClick={() => setRecovered((all) => all.slice(1))}>
                Dismiss
              </Button>
            </MessageBarActions>
          </MessageBar>
        )}
        {callStartBar}
        {load.status === "loaded" && load.stale !== null && (
          <ErrorBar
            title="The meeting list could not be updated"
            onGoneWithFocus={focusAfterBar}
            actions={
              <Button size="small" onClick={refresh}>
                Try again
              </Button>
            }
          >
            {load.stale}
          </ErrorBar>
        )}
        {startErrorBar}
        {stopError !== null && (
          <ErrorBar
            title="The meeting could not be stopped"
            onGoneWithFocus={focusAfterBar}
            actions={
              <Button size="small" appearance="transparent" onClick={() => setStopError(null)}>
                Dismiss
              </Button>
            }
          >
            {stopError}
          </ErrorBar>
        )}
        {folderNotice !== null && (
          <MessageBar intent="warning">
            <MessageBarBody>
              <MessageBarTitle>{folderNotice.title}</MessageBarTitle>
              {folderNotice.text}
            </MessageBarBody>
            <MessageBarActions>
              <Button size="small" appearance="transparent" onClick={() => setFolderNotice(null)}>
                Dismiss
              </Button>
            </MessageBarActions>
          </MessageBar>
        )}
        {deleteError !== null && (
          <MessageBar intent="error">
            <MessageBarBody>
              <MessageBarTitle>The meeting was not deleted</MessageBarTitle>
              {deleteError}
            </MessageBarBody>
            <MessageBarActions>
              <Button size="small" appearance="transparent" onClick={() => setDeleteError(null)}>
                Dismiss
              </Button>
            </MessageBarActions>
          </MessageBar>
        )}
        {behindIds.map((behindId) => (
          <MessageBar key={behindId} intent="info">
            <MessageBarBody>
              <MessageBarTitle>Your previous meeting is still finishing</MessageBarTitle>
              <span aria-live="polite">
                {cancellingIds.includes(behindId)
                  ? "Stopping. This can take a moment if a model is still working or loading."
                  : "Its final transcript and summary are being made. Cancel keeps the recording; you can re-transcribe it later."}
              </span>
            </MessageBarBody>
            <MessageBarActions>
              <Button
                size="small"
                disabled={cancellingIds.includes(behindId)}
                onClick={() => cancelFinishing(behindId)}
              >
                Cancel finishing
              </Button>
            </MessageBarActions>
          </MessageBar>
        ))}
        {view === "start" && <NewMeetingView onStart={start} onCancel={() => setView("detail")} />}
        {showMeeting && (meeting === null || starting) && <Spinner label="Starting the meeting" />}
        {showMeeting && meeting !== null && !starting && meeting.phase === "recording" && (
          <RecordingView
            meeting={meeting}
            timer={timer}
            levels={live.levels}
            onStop={stop}
            onCompact={() => goCompact(true)}
            onDismiss={live.dismissBanner}
            onKeepRecording={keepRecording}
            stopping={stopping}
          />
        )}
        {view === "detail" && (
          <Detail
            load={load}
            onRetry={refresh}
            onBarGone={focusAfterBar}
            selected={selected}
            ended={ended}
            behind={selected !== null && behindIds.includes(selected.id)}
            refresh={selected !== null ? (detailRefresh[selected.id] ?? 0) : 0}
            synced={(selected !== null ? (synced[selected.id] ?? 0) : 0) + peopleSynced}
            summaryStored={selected !== null ? (summaryStored[selected.id] ?? 0) : 0}
            onNewMeeting={newMeeting}
            nameVoices={nameVoices}
            timer={timer}
            jobs={jobs}
            handlers={detailHandlers}
          />
        )}
      </main>
      <Dialog
        modalType="alert"
        open={deleting !== null}
        onOpenChange={(_, d) => {
          if (!d.open && !deleteRunning.current) setDeleting(null);
        }}
      >
        <DialogSurface>
          <DialogBody>
            <DialogTitle>
              Delete &quot;{deleting !== null ? displayTitle(deleting.item) : ""}&quot;?
            </DialogTitle>
            <DialogContent>
              <Body1 as="p">{deleteAsked.text}</Body1>
              {deletePending && deleting !== null && stopsWork(deleting.ask) && (
                <Body1 as="p" role="status">
                  {STOPPING_TEXT}
                </Body1>
              )}
            </DialogContent>
            <DialogActions>
              {deleteAsked.confirm === null ? (
                <Button appearance="primary" onClick={() => setDeleting(null)}>
                  Close
                </Button>
              ) : (
                <>
                  {/* Focusable while disabled: focus must not fall out of the open modal. */}
                  <Button
                    appearance="primary"
                    disabledFocusable={deletePending}
                    onClick={() => {
                      if (deleting !== null) void confirmDelete(deleting.item, deleting.ask);
                    }}
                  >
                    {deleteAsked.confirm}
                  </Button>
                  <Button disabledFocusable={deletePending} onClick={() => setDeleting(null)}>
                    {deleteAsked.cancel ?? "Cancel"}
                  </Button>
                </>
              )}
            </DialogActions>
          </DialogBody>
        </DialogSurface>
      </Dialog>
      {renaming !== null && (
        <RenameMeetingDialog
          item={renaming}
          onSave={async (title) => {
            await ipc.renameMeeting(renaming.id, title);
            refresh();
          }}
          onClose={() => {
            // Back to the row it was opened from (the same row, keyed by id, after a rename).
            focusAfterFolders.current = `meeting:${renaming.id}`;
            setRenaming(null);
          }}
        />
      )}
      {/* Here, not in the Folders group: a delete unmounts the folder's row, and a dialog that
          unmounts with its own screen leaves the page hidden from screen readers (T7.3d). */}
      <Dialog
        modalType="alert"
        open={deletingFolder !== null}
        onOpenChange={(_, d) => {
          if (!d.open && !folderDeleteRunning.current) setDeletingFolder(null);
        }}
      >
        <DialogSurface>
          <DialogBody>
            <DialogTitle>Delete the folder &quot;{deletingFolder?.name ?? ""}&quot;?</DialogTitle>
            <DialogContent>
              {deletingCount === 0 ? (
                "The folder is empty, so only the folder goes."
              ) : (
                <>
                  <Body1 as="p">This folder holds {meetingCount(deletingCount)}.</Body1>
                  <RadioGroup
                    aria-label="What happens to its meetings"
                    value={deleteFolderMeetings ? "delete" : "keep"}
                    onChange={(_, d) => setDeleteFolderMeetings(d.value === "delete")}
                  >
                    <Radio value="keep" label="Keep the meetings. They stay in All meetings." />
                    <Radio
                      value="delete"
                      label="Delete the meetings too, with their recordings, transcripts, summaries and speaker names. Notes in your Obsidian vault stay."
                    />
                  </RadioGroup>
                </>
              )}
            </DialogContent>
            <DialogActions>
              {/* Focusable while disabled: focus must not fall out of the open modal. */}
              <Button
                appearance="primary"
                disabledFocusable={folderDeletePending}
                onClick={() => {
                  if (deletingFolder !== null) void confirmDeleteFolder(deletingFolder);
                }}
              >
                {deleteFolderMeetings && deletingCount > 0 ? "Delete folder and meetings" : "Delete folder"}
              </Button>
              <Button disabledFocusable={folderDeletePending} onClick={() => setDeletingFolder(null)}>
                Cancel
              </Button>
            </DialogActions>
          </DialogBody>
        </DialogSurface>
      </Dialog>
    </div>
  );
}

/** The caret of a list group's heading: right when closed, down when open. */
function CaretIcon({ open }: { open: boolean }) {
  return (
    <svg width="12" height="12" viewBox="0 0 12 12" fill="none" stroke="currentColor" aria-hidden="true">
      <path d={open ? "M3 4.5l3 3 3-3" : "M4.5 3l3 3-3 3"} />
    </svg>
  );
}

function TrashIcon() {
  return (
    <svg width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="currentColor" aria-hidden="true">
      <path d="M3 4.5h10M6.5 4.5V3a.5.5 0 0 1 .5-.5h2a.5.5 0 0 1 .5.5v1.5M4.5 4.5l.6 8.1a1 1 0 0 0 1 .9h3.8a1 1 0 0 0 1-.9l.6-8.1M7 7v4M9 7v4" />
    </svg>
  );
}

/** Renames a meeting from its row in the list (T12.102): the title as stored, saved on Save or
 * Enter; a refusal stays in the dialog with what was typed. The open meeting's heading reads the
 * list, so it follows. */
function RenameMeetingDialog({
  item,
  onSave,
  onClose,
}: {
  item: MeetingListItem;
  onSave(title: string): Promise<void>;
  onClose(): void;
}) {
  const [text, setText] = useState(item.title);
  const [error, setError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const save = async () => {
    if (saving) return;
    if (text === item.title) {
      onClose();
      return;
    }
    setSaving(true);
    try {
      await onSave(text);
      onClose();
    } catch (e) {
      setError(failureText(e));
      setSaving(false);
    }
  };
  return (
    <Dialog
      open
      onOpenChange={(_, d) => {
        if (!d.open && !saving) onClose();
      }}
    >
      <DialogSurface>
        <form
          onSubmit={(e) => {
            e.preventDefault();
            void save();
          }}
        >
          <DialogBody>
            <DialogTitle>Rename meeting</DialogTitle>
            <DialogContent>
              <Field label="Meeting title" validationState={error !== null ? "error" : "none"} validationMessage={error}>
                <Input
                  value={text}
                  autoFocus
                  onFocus={(e) => e.currentTarget.select()}
                  onChange={(_, d) => {
                    setText(d.value);
                    setError(null);
                  }}
                />
              </Field>
            </DialogContent>
            <DialogActions>
              {/* Focusable while saving: focus must not fall out of the open modal. */}
              <Button type="submit" appearance="primary" disabledFocusable={saving}>
                Save
              </Button>
              <Button disabledFocusable={saving} onClick={() => onClose()}>
                Cancel
              </Button>
            </DialogActions>
          </DialogBody>
        </form>
      </DialogSurface>
    </Dialog>
  );
}

/** What a row of the meeting list does; each call reaches `AppShell`'s current state. */
interface RowHandlers {
  select(id: string): void;
  remove(item: MeetingListItem): void;
  move(item: MeetingListItem, folder: string | null): void;
  newFolderFor(item: MeetingListItem): void;
  rename(item: MeetingListItem): void;
  rowRef(id: string, el: HTMLButtonElement | null): void;
}

function MeetingGroup({
  group,
  open,
  onToggle,
  selectedId,
  folders,
  handlers,
  workOf,
}: {
  group: DayGroup;
  /** Its meetings show (T12.103). */
  open: boolean;
  onToggle(): void;
  selectedId: string | null;
  folders: FolderListItem[];
  handlers: RowHandlers;
  /** What the window heard each meeting's work doing (T12.76). */
  workOf(m: MeetingListItem): MeetingWork | undefined;
}) {
  const styles = useStyles();
  const headingId = useId();
  const listId = useId();
  return (
    <li className={styles.group}>
      {/* The heading sits outside the group, which holds only its meetings' rows. */}
      <h2 className={styles.groupHeadingLine}>
        <button
          type="button"
          className={styles.groupToggle}
          aria-expanded={open}
          aria-controls={open ? listId : undefined}
          onClick={onToggle}
        >
          <CaretIcon open={open} />
          <Caption1Strong id={headingId}>{group.label}</Caption1Strong>
          {/* How many it holds, while closed: greyed, and not part of the group's name. */}
          {!open && (
            <Caption1 className={styles.groupCount} aria-hidden="true">
              ({group.meetings.length})
            </Caption1>
          )}
        </button>
      </h2>
      <div role="group" aria-labelledby={headingId}>
        {open && (
          <ul id={listId} className={styles.list}>
            {group.meetings.map((m) => (
              <MeetingRow
                key={m.id}
                m={m}
                work={workOf(m)}
                selected={m.id === selectedId}
                folders={folders}
                handlers={handlers}
              />
            ))}
          </ul>
        )}
      </div>
    </li>
  );
}

/** The style of each row dot (T12.76). */
const DOT_CLASS: Record<RowDot, "recordingDot" | "workingDot" | "newSummaryDot"> = {
  recording: "recordingDot",
  working: "workingDot",
  newSummary: "newSummaryDot",
};

/** One row of the meeting list. Memoised: every prop is the row's own or never changes, so a
 * live meeting's landed lines leave the list alone (T9.24). `work`: what the window heard the
 * meeting's work doing (T12.76). */
const MeetingRow = memo(function MeetingRow({
  m,
  work,
  selected: isSelected,
  folders,
  handlers: h,
}: {
  m: MeetingListItem;
  work: MeetingWork | undefined;
  selected: boolean;
  folders: FolderListItem[];
  handlers: RowHandlers;
}) {
  const styles = useStyles();
  const dot = rowDot(m, work);
  // The delete dialog opens with no trigger of its own: on Cancel it hands focus back to where it
  // was, the row or its trash can.
  const restoreFocus = useRestoreFocusTarget();
  const rowRef = useCallback((el: HTMLButtonElement | null) => h.rowRef(m.id, el), [h, m.id]);
  return (
    <li className={styles.rowItem}>
      {/* A right-click, or the Menu key or Shift+F10 on the focused row. */}
      <Menu openOnContext>
        <MenuTrigger disableButtonEnhancement>
          <Button
            {...restoreFocus}
            ref={rowRef}
            appearance="subtle"
            className={mergeClasses(styles.row, isSelected && styles.rowSelected)}
            aria-current={isSelected ? "true" : undefined}
            onClick={() => h.select(m.id)}
            onKeyDown={openMenuFromKeyboard}
          >
            <span className={styles.rowText}>
              <Body1 className={mergeClasses("earshot-row-title", styles.rowTitle)}>{displayTitle(m)}</Body1>
              <Caption1 className={styles.rowMeta}>
                {dot !== null && (
                  <span className={mergeClasses(styles.statusDot, styles[DOT_CLASS[dot]])} data-dot={dot} aria-hidden="true" />
                )}
                {secondaryLine(m, work)}
              </Caption1>
            </span>
          </Button>
        </MenuTrigger>
        <MenuPopover>
          <MenuList>
            <MenuItem onClick={() => h.rename(m)}>Rename...</MenuItem>
            {/* A meeting is filed once it has finished recording. */}
            <Menu>
              <MenuTrigger disableButtonEnhancement>
                <MenuItem disabled={m.state === "Recording" || m.state === "UnfinishedElsewhere"}>Move to folder</MenuItem>
              </MenuTrigger>
              <MenuPopover>
                <MenuList
                  checkedValues={{ folder: [m.folder_id ?? ""] }}
                  onCheckedValueChange={(_, d) => {
                    const to = d.checkedItems[0] ?? "";
                    if (to !== (m.folder_id ?? "")) h.move(m, to === "" ? null : to);
                  }}
                >
                  {folders.map((f) => (
                    <MenuItemRadio key={f.id} name="folder" value={f.id}>
                      {f.name}
                    </MenuItemRadio>
                  ))}
                  {folders.length > 0 && <MenuDivider />}
                  <MenuItem onClick={() => h.newFolderFor(m)}>New folder...</MenuItem>
                  <MenuItemRadio name="folder" value="">
                    No folder
                  </MenuItemRadio>
                </MenuList>
              </MenuPopover>
            </Menu>
            <MenuItem onClick={() => h.remove(m)}>Delete meeting...</MenuItem>
          </MenuList>
        </MenuPopover>
      </Menu>
      <Button
        appearance="subtle"
        size="small"
        icon={<TrashIcon />}
        {...restoreFocus}
        aria-label={`Delete ${displayTitle(m)}`}
        className={mergeClasses("earshot-row-delete", styles.rowDelete)}
        onClick={() => h.remove(m)}
      />
    </li>
  );
});

/** The meeting that has ended, as its page shows it. */
interface EndedMeeting {
  id: string;
  /** Its final transcript and summary are still being made. */
  finishing: boolean;
  status: ReactNode;
}

/** What the open meeting's page does: one object for the window's life (T14.51). */
interface DetailHandlers {
  onChanged: () => void;
  onJobStarted: (id: string, job: JobKind) => void;
  onJobDismissed: (id: string) => void;
  onJobCancel: (id: string) => void;
  /** The Speakers panel's "Manage people": Settings on the People page. */
  onManagePeople: () => void;
}

/** The meeting's page, rendered only when one of its own props changes (T14.51). */
const MemoMeetingDetailView = memo(MeetingDetailView);

/** The open meeting's page with its handlers bound to it, memoised: the window renders on every
 * event of a live meeting, and none of them may render the open transcript (T14.51). */
const OpenMeeting = memo(function OpenMeeting({
  item,
  status,
  finishing,
  refresh,
  synced,
  summaryStored,
  nameVoices,
  timer,
  job,
  handlers,
}: {
  item: MeetingListItem;
  status: ReactNode;
  finishing: boolean;
  refresh: number;
  synced: number;
  summaryStored: number;
  nameVoices: number;
  timer: Timer;
  job: JobView | undefined;
  handlers: DetailHandlers;
}) {
  const id = item.id;
  const onJobStarted = useCallback((kind: JobKind) => handlers.onJobStarted(id, kind), [handlers, id]);
  const onJobDismissed = useCallback(() => handlers.onJobDismissed(id), [handlers, id]);
  const onJobCancel = useCallback(() => handlers.onJobCancel(id), [handlers, id]);
  return (
    <MemoMeetingDetailView
      item={item}
      status={status ?? undefined}
      finishing={finishing}
      initialTab={finishing ? "transcript" : "summary"}
      refresh={refresh}
      synced={synced}
      showSummary={summaryStored}
      nameVoices={nameVoices}
      onChanged={handlers.onChanged}
      timer={timer}
      job={job}
      onJobStarted={onJobStarted}
      onJobDismissed={onJobDismissed}
      onJobCancel={onJobCancel}
      onManagePeople={handlers.onManagePeople}
    />
  );
});

function Detail({
  load,
  onRetry,
  onBarGone,
  selected,
  ended,
  behind,
  refresh,
  synced,
  summaryStored,
  onNewMeeting,
  nameVoices,
  timer,
  jobs,
  handlers,
}: {
  load: Load;
  /** Reads the meeting list again, after a first read that failed (T14.16). */
  onRetry: () => void;
  /** Puts focus back on the screen when the failed-read bar goes while it holds focus. */
  onBarGone: () => void;
  selected: MeetingListItem | null;
  ended: EndedMeeting | null;
  /** The selected meeting is still finishing behind a newer one the screen follows (T14.15). */
  behind: boolean;
  /** Changes when the selected meeting's final transcript or summary result arrived. */
  refresh: number;
  /** Changes when sync changed the selected meeting or any person (T12.81). */
  synced: number;
  /** Changes when a summary of the selected meeting was stored. */
  summaryStored: number;
  onNewMeeting: () => void;
  nameVoices: number;
  timer: Timer;
  jobs: Record<string, JobView>;
  handlers: DetailHandlers;
}) {  const styles = useStyles();
  if (load.status === "loading") {
    return <Spinner label="Loading meetings" />;
  }
  // The whole window shows the newer-data screen instead.
  if (load.status === "newer" || load.status === "dataFolder") return null;
  if (load.status === "failed") {
    return (
      <ErrorBar
        title="Meetings could not be loaded"
        onGoneWithFocus={onBarGone}
        actions={
          <Button size="small" onClick={onRetry}>
            Try again
          </Button>
        }
      >
        {load.message}
      </ErrorBar>
    );
  }
  if (load.meetings.length === 0 || selected === null) {
    return (
      <div className={styles.empty}>
        <Title2 as="h1" className={styles.heading}>
          Record your first meeting
        </Title2>
        <Body1>Earshot writes the transcript and a summary while you talk.</Body1>
        <Button appearance="primary" onClick={onNewMeeting}>
          New meeting
        </Button>
      </div>
    );
  }
  // Only the page of the meeting that has ended says how it finishes; the draft transcript is
  // what there is to read meanwhile.
  const own = ended !== null && ended.id === selected.id ? ended : null;
  // Finishing by its own state: the meeting the screen follows, or one finishing behind it
  // (whose progress and Cancel are the bar above every page).
  const finishing = own?.finishing ?? behind;
  return (
    <OpenMeeting
      key={selected.id}
      item={selected}
      status={own?.status}
      finishing={finishing}
      refresh={refresh}
      synced={synced}
      summaryStored={summaryStored}
      nameVoices={nameVoices}
      timer={timer}
      job={jobs[selected.id]}
      handlers={handlers}
    />
  );
}
