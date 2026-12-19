import { useEffect, useId, useRef } from "react";
import { ShieldAlert } from "lucide-react";
import type { PendingConfirmation } from "../types/overfly";

interface ApprovalModalProps {
  request: PendingConfirmation | null;
  onDecision: (approved: boolean) => void;
}

export function ApprovalModal({ request, onDecision }: ApprovalModalProps) {
  const dialogRef = useRef<HTMLDialogElement>(null);
  const titleId = useId();

  useEffect(() => {
    const dlg = dialogRef.current;
    if (!dlg) return;
    if (request && !dlg.open) {
      dlg.returnValue = "";
      dlg.showModal();
    } else if (!request && dlg.open) {
      dlg.close();
    }
  }, [request]);

  const handleClose = () => {
    const dlg = dialogRef.current;
    if (!dlg) return;
    const choice = dlg.returnValue;
    dlg.returnValue = "";
    onDecision(choice === "approve");
  };

  return (
    <dialog
      ref={dialogRef}
      className="overfly-dialog"
      aria-labelledby={titleId}
      onClose={handleClose}
    >
      {request && (
        <div className="overfly-dialog-body">
          <div className="overfly-dialog-head">
            <ShieldAlert size={20} className="icon-amber" aria-hidden="true" />
            <h1 id={titleId}>{request.summary}</h1>
          </div>
          <p className="overfly-dialog-reason">{request.reason}</p>
          <pre className="overfly-code-block">{request.argsPreview}</pre>
          <form method="dialog" className="overfly-dialog-actions">
            <button type="submit" value="cancel" className="btn-secondary" autoFocus>
              Cancel action
            </button>
            <button type="submit" value="approve" className="btn-danger">
              Allow once
            </button>
          </form>
        </div>
      )}
    </dialog>
  );
}
