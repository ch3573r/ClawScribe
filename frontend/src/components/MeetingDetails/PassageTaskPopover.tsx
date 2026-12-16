'use client';

import { useEffect, useId, useMemo, useRef, useState, type FormEvent } from 'react';
import { Button } from '@/components/ui/button';
import { DateInput } from '@/components/ui/date-input';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { Popover, PopoverAnchor, PopoverContent } from '@/components/ui/popover';
import { Textarea } from '@/components/ui/textarea';
import { useSummaryConfig } from '@/contexts/ConfigContext';
import { classifySummaryProvider } from '@/lib/privacy';
import type { TranscriptPassage } from '@/lib/transcript-passage';
import { addTaskFromPassage, cancelPassageTaskDraft, draftTaskFromPassage, LOCAL_ONLY_DRAFT_BLOCKED, type PassageTaskDraft } from '@/services/meetingActionsService';

function message(error: unknown) {
  return error instanceof Error ? error.message : String(error);
}

type DraftState = { key: string } & ({ task: PassageTaskDraft } | { error: string });

/** Prefill a hand-written task with the selected words when they fit in a title. */
function manualDraft(passage: TranscriptPassage): PassageTaskDraft {
  const selected = passage.selectedText?.split(/\s+/).join(' ').trim() ?? '';
  return { title: selected.length <= 255 ? selected : '', owner: null, dueDate: null, details: null };
}

export function PassageTaskPopover({ meetingId, passage, anchor, anchorRect, onClose, onReturnFocus, onAdded }: {
  meetingId: string;
  passage: TranscriptPassage;
  anchor: HTMLButtonElement;
  anchorRect: DOMRect;
  onClose: () => void;
  onReturnFocus: () => void;
  onAdded: (actionId: string) => void;
}) {
  const { modelConfig: { provider, model, ollamaEndpoint, customOpenAIEndpoint, organization, project } } = useSummaryConfig();
  const configured = Boolean(provider.trim() && model.trim());
  const destination = classifySummaryProvider(provider.trim(), { ollamaEndpoint, customEndpoint: customOpenAIEndpoint });
  const destinationKey = JSON.stringify([provider, model, ollamaEndpoint, customOpenAIEndpoint, organization, project]);
  const anchorRef = useMemo(() => ({ current: {
    getBoundingClientRect: () => anchor.isConnected ? anchor.getBoundingClientRect() : anchorRect,
  } }), [anchor, anchorRect]);
  const contentRef = useRef<HTMLDivElement>(null);
  const titleRef = useRef<HTMLInputElement>(null);
  const cancelRef = useRef<HTMLButtonElement>(null);
  const [request, setRequest] = useState<{ destination: string; attempt: number; allowRemote: boolean }>({ destination: '', attempt: 0, allowRemote: false });
  const [draft, setDraft] = useState<DraftState | null>(null);
  const [manual, setManual] = useState(() => manualDraft(passage));
  const [saving, setSaving] = useState(false);
  const [saveError, setSaveError] = useState('');
  const pendingSave = useRef(false);
  const mounted = useRef(false);
  const id = useId();
  const key = JSON.stringify([destinationKey, request.attempt]);
  const looksLocal = destination.kind === 'local';
  const allowRemote = request.destination === destinationKey && request.allowRemote;
  const mayDraft = configured && (looksLocal || allowRemote);
  const current = mayDraft && draft?.key === key ? draft : null;
  const draftError = current && 'error' in current ? current.error : null;
  const needsPermission = configured && (!looksLocal || allowRemote || draftError === LOCAL_ONLY_DRAFT_BLOCKED);
  // If Rust rejected a supposedly local endpoint, the React label is stale or unverified.
  const permissionLabel = looksLocal ? 'configured provider' : destination.label;
  // Manual entry is available without authorizing a model or after a draft error.
  const task = current && 'task' in current ? current.task : !mayDraft || current ? manual : null;
  const ready = Boolean(task);

  useEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; };
  }, []);

  useEffect(() => {
    setRequest(previous => previous.destination && previous.destination !== destinationKey
      ? { ...previous, destination: '', allowRemote: false } : previous);
  }, [destinationKey]);

  useEffect(() => {
    if (!mayDraft) return;
    let active = true;
    let pendingId: string | undefined;
    // Defer starting so React's mount/cleanup replay doesn't invoke the model twice.
    void Promise.resolve().then(async () => {
      if (!active) return;
      try {
        pendingId = globalThis.crypto.randomUUID();
        const task = await draftTaskFromPassage(meetingId, passage, provider, model, pendingId, allowRemote);
        if (active) setDraft({ key, task });
      } catch (error) {
        if (active) setDraft({ key, error: message(error) });
      } finally {
        pendingId = undefined;
      }
    });
    // Also runs before the effect starts the next attempt on Retry.
    return () => {
      active = false;
      if (pendingId) void cancelPassageTaskDraft(pendingId).catch(() => {});
    };
  }, [mayDraft, allowRemote, key, meetingId, model, passage, provider]);

  function requestDraft(allowRemote: boolean) {
    if (pendingSave.current) return;
    setSaveError('');
    cancelRef.current?.focus();
    setRequest(previous => ({ destination: destinationKey, attempt: previous.attempt + 1, allowRemote }));
  }

  useEffect(() => {
    const focused = contentRef.current?.ownerDocument.activeElement;
    if (ready && (focused === cancelRef.current || focused === contentRef.current)) titleRef.current?.focus();
  }, [ready]);

  function update(patch: Partial<PassageTaskDraft>) {
    if (current && 'task' in current) {
      setDraft(previous => previous?.key === key && 'task' in previous
        ? { key, task: { ...previous.task, ...patch } } : previous);
    } else {
      setManual(previous => ({ ...previous, ...patch }));
    }
  }

  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (!task?.title.trim() || pendingSave.current) return;
    pendingSave.current = true;
    setSaving(true);
    setSaveError('');
    try {
      const actionId = await addTaskFromPassage(meetingId, passage.transcriptIds, task);
      if (mounted.current) onAdded(actionId);
    } catch (error) {
      if (mounted.current) setSaveError(message(error));
    } finally {
      pendingSave.current = false;
      if (mounted.current) setSaving(false);
    }
  }

  return <Popover modal open onOpenChange={open => { if (!open && !pendingSave.current) onClose(); }}>
    <PopoverAnchor virtualRef={anchorRef} />
    <PopoverContent ref={contentRef} side="right" align="start" collisionPadding={12} aria-labelledby={`${id}-heading`}
      className="w-80 max-w-[calc(100vw-1.5rem)] max-h-[var(--radix-popover-content-available-height)] overflow-y-auto space-y-3"
      onCloseAutoFocus={event => { event.preventDefault(); onReturnFocus(); }}>
      <h3 id={`${id}-heading`} className="text-sm font-semibold">Mark as task</h3>
      {!configured && <p role="status" className="text-sm text-muted-foreground">Choose a summary model in Settings to draft tasks automatically, or enter the task yourself.</p>}
      {needsPermission && (looksLocal
        ? <p className="text-sm text-muted-foreground">Drafting with the saved provider may send this passage outside this PC. Check Summary settings if you expected a local model.</p>
        : <p className="text-sm text-muted-foreground">Drafting sends text from this passage to {destination.label}.</p>)}
      {mayDraft && !current && <p role="status" className="text-sm text-muted-foreground">Reading the passage…</p>}
      {needsPermission && (!allowRemote || draftError) && <Button type="button" size="sm" variant="outline" disabled={saving} onClick={() => requestDraft(true)}>
        Draft with {permissionLabel}
      </Button>}
      {draftError && <>
        <p role="alert" className="text-sm text-destructive">{draftError}</p>
        {!needsPermission && <p className="text-sm text-muted-foreground">Retry, or enter the task yourself.</p>}
      </>}
      <form className="space-y-3" onSubmit={event => void submit(event)}>
        {task && <fieldset disabled={saving} className="space-y-3">
          <div className="space-y-1">
            <Label htmlFor={`${id}-title`}>Title</Label>
            <Input ref={titleRef} id={`${id}-title`} required maxLength={255} value={task.title} onChange={event => update({ title: event.target.value })} />
          </div>
          <div className="grid grid-cols-2 gap-3">
            <div className="min-w-0 space-y-1">
              <Label htmlFor={`${id}-owner`}>Owner</Label>
              <Input id={`${id}-owner`} maxLength={160} value={task.owner ?? ''} onChange={event => update({ owner: event.target.value || null })} />
            </div>
            <div className="min-w-0 space-y-1">
              <Label htmlFor={`${id}-date`}>Due date</Label>
              <DateInput id={`${id}-date`} value={task.dueDate ?? null} onChange={dueDate => update({ dueDate })} />
            </div>
          </div>
          <div className="space-y-1">
            <Label htmlFor={`${id}-details`}>Details</Label>
            <Textarea id={`${id}-details`} maxLength={4000} rows={3} value={task.details ?? ''}
              onChange={event => update({ details: event.target.value || null })}
              onKeyDown={event => {
                if (event.key !== 'Enter' || event.shiftKey || event.nativeEvent.isComposing) return;
                event.preventDefault();
                event.currentTarget.form?.requestSubmit();
              }} />
          </div>
        </fieldset>}
        {saveError && <p role="alert" className="text-sm text-destructive">{saveError}</p>}
        <div className="flex justify-end gap-2">
          <Button ref={cancelRef} type="button" size="sm" variant="ghost" disabled={saving} onClick={onClose}>Cancel</Button>
          {draftError && !needsPermission && <Button type="button" size="sm" variant="outline" disabled={saving} onClick={() => requestDraft(false)}>Retry</Button>}
          {task && <Button type="submit" size="sm" disabled={saving || !task.title.trim()}>{saving ? 'Adding task…' : 'Add task'}</Button>}
        </div>
      </form>
    </PopoverContent>
  </Popover>;
}
