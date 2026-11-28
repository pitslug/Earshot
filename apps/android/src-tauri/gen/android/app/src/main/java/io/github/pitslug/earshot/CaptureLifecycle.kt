package io.github.pitslug.earshot

/**
 * The capture service's session rules (T10.3) as one pure function: no Android types, no I/O.
 * [CaptureService] turns what happens (a plugin request, an intent, the reader ending, the
 * service being destroyed) into a [CaptureCommand], asks [transition] for the new state and the
 * [CaptureAction]s, and only applies those actions. A JVM test can drive [transition] directly.
 *
 * The rules:
 * - a session id is started at most once (Rust never reuses one, and the plugin refuses any
 *   start while a session is requested, the same session included);
 * - one session records at a time; every start and stop names its session;
 * - a stop for a session that is neither requested nor recording changes nothing;
 * - a start for the session already recording changes nothing, even if the foreground was
 *   refused this time (it is already a foreground service);
 * - a start refused the foreground, or arriving while another session records, is reported
 *   ([FAIL_FOREGROUND], [FAIL_BUSY]);
 * - a stop that could not be delivered as an intent cancels its session: that session's start,
 *   when it arrives, records nothing, and if its reader already runs it is stopped;
 * - whenever nothing records the service is asked to finish ([CaptureAction.Finish]), which
 *   ends it only if no newer start is queued.
 */
object CaptureLifecycle {
  /** Failure codes, the same numbers as earshot-capture-android's `FAIL_*` (pinned by tests). */
  const val FAIL_RECORDER = 1
  const val FAIL_READ = 2
  const val FAIL_SERVICE_ENDED = 3
  const val FAIL_FOREGROUND = 4
  const val FAIL_BUSY = 5

  /** The new state and what to do, for [state] after [command]. */
  fun transition(state: CaptureState, command: CaptureCommand): CaptureTransition {
    val actions = mutableListOf<CaptureAction>()
    var requested = state.requested
    var recording = state.recording
    var cancelled = state.cancelled
    var finish = false
    when (command) {
      is CaptureCommand.Request -> requested = command.session
      is CaptureCommand.AskStop -> {
        val session = command.session
        if (session > 0L && (session == requested || session == recording)) {
          if (requested == session) requested = 0L
          actions.add(CaptureAction.SendStop(session))
        }
      }
      is CaptureCommand.StopUndelivered -> {
        cancelled = cancelled + command.session
        if (recording == command.session) {
          actions.add(CaptureAction.StopReader(recording))
          recording = 0L
          cancelled = cancelled - command.session
        }
        finish = true
      }
      is CaptureCommand.Start -> {
        val session = command.session
        when {
          // First, so even an invalid start of a cancelled session removes its entry.
          session in cancelled -> cancelled = cancelled - session
          session <= 0L || command.rate <= 0 -> {}
          recording == session -> {} // the same start twice: already recording
          !command.foreground -> {
            actions.add(CaptureAction.Report(session, FAIL_FOREGROUND))
            if (requested == session) requested = 0L
          }
          recording == 0L -> {
            recording = session
            actions.add(CaptureAction.StartReader(session, command.rate))
          }
          else -> actions.add(CaptureAction.Report(session, FAIL_BUSY))
        }
        // A start that did not end up recording leaves nothing requested, or the plugin would
        // refuse every later start as busy.
        if (session > 0L && recording != session && requested == session) requested = 0L
        finish = true
      }
      is CaptureCommand.Stop -> {
        if (command.session > 0L && recording == command.session) {
          actions.add(CaptureAction.StopReader(recording))
          if (requested == recording) requested = 0L
          recording = 0L
        }
        finish = true
      }
      is CaptureCommand.ReaderEnded -> {
        if (command.session > 0L && recording == command.session) {
          actions.add(CaptureAction.StopReader(recording))
          if (requested == recording) requested = 0L
          recording = 0L
          finish = true
        }
      }
      is CaptureCommand.Destroyed -> {
        if (recording != 0L) {
          // Ended by the system: Rust hears of it. (A stop Rust asked for cleared it first.)
          actions.add(CaptureAction.StopReader(recording))
          actions.add(CaptureAction.Report(recording, FAIL_SERVICE_ENDED))
          if (requested == recording) requested = 0L
          recording = 0L
        }
      }
    }
    if (finish && recording == 0L) actions.add(CaptureAction.Finish)
    return CaptureTransition(CaptureState(requested, recording, cancelled), actions)
  }
}

/** The service's sessions. 0 means none. */
data class CaptureState(
  /**
   * The session last asked to start (the plugin's busy check): cleared when it is asked to stop,
   * when its reader stops or ends, and when its start did not end up recording.
   */
  val requested: Long = 0L,
  /** The session the reader records. */
  val recording: Long = 0L,
  /** Sessions whose stop could not be delivered before their start arrived. */
  val cancelled: Set<Long> = emptySet(),
)

/** What happened. */
sealed class CaptureCommand {
  /** The plugin started the service for [session]. */
  data class Request(val session: Long) : CaptureCommand()
  /** The plugin asked to stop [session]. */
  data class AskStop(val session: Long) : CaptureCommand()
  /** The stop of [session] could not be sent to the service as an intent. */
  data class StopUndelivered(val session: Long) : CaptureCommand()
  /** A start intent arrived; [foreground] says whether Android made it a foreground service. */
  data class Start(val session: Long, val rate: Int, val foreground: Boolean) : CaptureCommand()
  /** A stop intent arrived. */
  data class Stop(val session: Long) : CaptureCommand()
  /** The reader of [session] ended on its own (it has reported why). */
  data class ReaderEnded(val session: Long) : CaptureCommand()
  /** The service is being destroyed. */
  object Destroyed : CaptureCommand()
}

/** What to do. */
sealed class CaptureAction {
  data class StartReader(val session: Long, val rate: Int) : CaptureAction()
  data class StopReader(val session: Long) : CaptureAction()
  data class Report(val session: Long, val code: Int) : CaptureAction()
  data class SendStop(val session: Long) : CaptureAction()
  /** Nothing records: end the service, unless a newer start is queued. */
  object Finish : CaptureAction()
}

/** The result of [CaptureLifecycle.transition]. */
data class CaptureTransition(val state: CaptureState, val actions: List<CaptureAction>)
