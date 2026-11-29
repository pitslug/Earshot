// The question before exporting a meeting that was exported before (T14.63): exporting again
// replaces the whole Obsidian note. No title, by the owner's wording: the sentence is the
// question, and it names the dialog for a screen reader.

import {
  Button,
  Dialog,
  DialogActions,
  DialogBody,
  DialogContent,
  DialogSurface,
  useId,
} from "@fluentui/react-components";

import { REEXPORT_COPY } from "./reexportCopy";

/** Open while `open`; "Export again" calls `onExport`, "Cancel" (or Esc) only `onClose`.
 * `surfaceClassName` goes on the dialog's surface: the phone sizes its buttons to its touch
 * rules through it (the rules stay in `PhoneShell.tsx`). */
export function ReexportQuestion({
  open,
  onExport,
  onClose,
  surfaceClassName,
}: {
  open: boolean;
  onExport(): void;
  onClose(): void;
  surfaceClassName?: string;
}) {
  const textId = useId("reexport-text");
  return (
    <Dialog
      modalType="alert"
      open={open}
      onOpenChange={(_, d) => {
        if (!d.open) onClose();
      }}
    >
      <DialogSurface aria-labelledby={textId} className={surfaceClassName}>
        <DialogBody>
          <DialogContent id={textId}>{REEXPORT_COPY.single}</DialogContent>
          <DialogActions>
            <Button
              appearance="primary"
              onClick={() => {
                onClose();
                onExport();
              }}
            >
              {REEXPORT_COPY.confirm}
            </Button>
            <Button onClick={onClose}>{REEXPORT_COPY.cancel}</Button>
          </DialogActions>
        </DialogBody>
      </DialogSurface>
    </Dialog>
  );
}
