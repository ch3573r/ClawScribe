import { X } from 'lucide-react';
import { bookmarkTime } from '@/lib/library';
import type { RemoveTaskMark, TaskMark } from '@/lib/transcript-passage';
import { Button } from './ui/button';

export function TaskMarkBadge({ mark, busy, showPreview, onRemove, onRemoved }: {
  mark: TaskMark;
  busy?: boolean;
  showPreview?: boolean;
  onRemove?: RemoveTaskMark;
  onRemoved?: () => void;
}) {
  const time = bookmarkTime(mark.start_seconds);
  return (
    <div className="inline-flex min-w-0 max-w-full flex-col rounded bg-muted py-0.5 pl-1.5 pr-1 text-xs text-muted-foreground">
      <div className="flex items-center gap-1">
        <span>Marked as task</span>
        <span className="tabular-nums">· {time}</span>
        {onRemove && <Button type="button" variant="ghost" size="icon" className="size-6 aria-disabled:opacity-50"
          aria-label={`Remove task mark at ${time}`} aria-disabled={busy} aria-busy={busy}
          onClick={() => { if (!busy) void onRemove(mark.id, onRemoved); }}>
          <X className="size-3.5" aria-hidden />
        </Button>}
      </div>
      {showPreview && mark.text && <p className="line-clamp-2 break-words pr-1">{mark.text}</p>}
    </div>
  );
}
