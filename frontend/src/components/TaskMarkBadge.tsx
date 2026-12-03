import { X } from 'lucide-react';
import { bookmarkTime } from '@/lib/library';
import type { TaskMark } from '@/lib/transcript-passage';
import { Button } from './ui/button';
import { Tooltip, TooltipContent, TooltipTrigger } from './ui/tooltip';

export function TaskMarkBadge({ mark, onRemove }: { mark: TaskMark; onRemove?: (id: string) => void }) {
  const time = bookmarkTime(mark.start_seconds);
  return (
    <span className="inline-flex items-center gap-1 rounded bg-muted py-0.5 pl-1.5 pr-1 text-xs text-muted-foreground">
      <Tooltip><TooltipTrigger asChild><span>Marked as task</span></TooltipTrigger>
        <TooltipContent>Marked as task at {time}</TooltipContent>
      </Tooltip>
      {onRemove && <Tooltip><TooltipTrigger asChild>
        <Button type="button" variant="ghost" size="icon" className="size-6" aria-label={`Remove task mark at ${time}`} onClick={() => onRemove(mark.id)}>
          <X className="size-3.5" aria-hidden />
        </Button>
      </TooltipTrigger><TooltipContent>Remove task mark at {time}</TooltipContent></Tooltip>}
    </span>
  );
}
