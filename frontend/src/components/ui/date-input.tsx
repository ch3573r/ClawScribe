"use client"

import * as React from "react"
import { CalendarDays, ChevronLeft, ChevronRight } from "lucide-react"

import { Button } from "@/components/ui/button"
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover"
import { firstDayOfWeek, monthGrid, parseIsoDate, shiftIsoDate, toIsoDate } from "@/lib/date-input"
import { cn } from "@/lib/utils"

export interface DateInputProps {
  id?: string
  /** ISO calendar day (YYYY-MM-DD), or null for no date. */
  value: string | null
  onChange: (value: string | null) => void
  disabled?: boolean
  placeholder?: string
  className?: string
  "aria-label"?: string
  "aria-describedby"?: string
}

/**
 * A calendar day picker. It shows the day with the month name in the
 * interface locale, so no numeric order such as mm/dd/yyyy has to be guessed,
 * and it reads and writes the ISO value unchanged.
 */
export function DateInput({ id, value, onChange, disabled, placeholder = "No date", className, "aria-label": ariaLabel, "aria-describedby": ariaDescribedBy }: DateInputProps) {
  const [open, setOpen] = React.useState(false)
  const selected = parseIsoDate(value)
  const today = toIsoDate(new Date())
  const [focused, setFocused] = React.useState(value && selected ? value : today)
  const grid = React.useRef<HTMLDivElement>(null)
  const weekStart = React.useMemo(() => firstDayOfWeek(), [])
  const shown = parseIsoDate(focused) ?? new Date()
  const days = monthGrid(shown.getFullYear(), shown.getMonth(), weekStart)
  const label = selected ? new Intl.DateTimeFormat(undefined, { dateStyle: "medium" }).format(selected) : null
  const monthLabel = new Intl.DateTimeFormat(undefined, { month: "long", year: "numeric" }).format(shown)
  const weekdays = days.slice(0, 7).map(day => {
    const date = parseIsoDate(day.iso) ?? new Date()
    return { short: new Intl.DateTimeFormat(undefined, { weekday: "narrow" }).format(date), long: new Intl.DateTimeFormat(undefined, { weekday: "long" }).format(date) }
  })

  React.useEffect(() => {
    if (open) setFocused(value && parseIsoDate(value) ? value : toIsoDate(new Date()))
  }, [open, value])
  React.useEffect(() => {
    if (open) grid.current?.querySelector<HTMLButtonElement>(`[data-day="${focused}"]`)?.focus()
  }, [open, focused])

  const choose = (next: string | null) => {
    onChange(next)
    setOpen(false)
  }
  const onGridKey = (event: React.KeyboardEvent) => {
    const moves: Record<string, [number, number]> = {
      ArrowLeft: [-1, 0], ArrowRight: [1, 0], ArrowUp: [-7, 0], ArrowDown: [7, 0], PageUp: [0, -1], PageDown: [0, 1],
    }
    const move = moves[event.key]
    if (!move) return
    event.preventDefault()
    setFocused(current => shiftIsoDate(current, move[0], move[1]))
  }

  return (
    <Popover open={open} onOpenChange={setOpen}>
      <PopoverTrigger asChild>
        <Button id={id} type="button" variant="outline" disabled={disabled}
          aria-label={ariaLabel ? `${ariaLabel}: ${label ?? placeholder}` : undefined}
          aria-describedby={ariaDescribedBy}
          className={cn("h-9 w-full justify-start gap-2 px-3 font-normal", !label && "text-muted-foreground", className)}>
          <CalendarDays aria-hidden="true" />
          <span className="truncate">{label ?? placeholder}</span>
        </Button>
      </PopoverTrigger>
      <PopoverContent align="start" className="w-auto p-3" onOpenAutoFocus={event => event.preventDefault()}>
        <div className="mb-2 flex items-center justify-between gap-2">
          <Button type="button" variant="ghost" size="icon" className="h-7 w-7" aria-label="Previous month" onClick={() => setFocused(current => shiftIsoDate(current, 0, -1))}><ChevronLeft /></Button>
          <p className="text-sm font-medium" aria-live="polite">{monthLabel}</p>
          <Button type="button" variant="ghost" size="icon" className="h-7 w-7" aria-label="Next month" onClick={() => setFocused(current => shiftIsoDate(current, 0, 1))}><ChevronRight /></Button>
        </div>
        <div ref={grid} role="group" aria-label={monthLabel} onKeyDown={onGridKey} className="grid grid-cols-7 gap-0.5">
          {weekdays.map(day => <span key={day.long} aria-hidden="true" title={day.long} className="flex h-7 items-center justify-center text-xs text-muted-foreground">{day.short}</span>)}
          {days.map(day => {
            const isSelected = day.iso === value
            return (
              <Button key={day.iso} type="button" variant="ghost" data-day={day.iso} tabIndex={day.iso === focused ? 0 : -1}
                aria-pressed={isSelected} aria-current={day.iso === today ? "date" : undefined}
                aria-label={new Intl.DateTimeFormat(undefined, { dateStyle: "full" }).format(parseIsoDate(day.iso) ?? new Date())}
                onClick={() => choose(day.iso)}
                className={cn("h-8 w-8 p-0 text-sm font-normal tabular-nums", !day.inMonth && "text-muted-foreground",
                  day.iso === today && "font-semibold underline underline-offset-4",
                  isSelected && "bg-primary text-primary-foreground hover:bg-primary hover:text-primary-foreground")}>
                {day.day}
              </Button>
            )
          })}
        </div>
        <div className="mt-2 flex justify-between gap-2 border-t border-border pt-2">
          <Button type="button" variant="ghost" size="sm" onClick={() => choose(today)}>Today</Button>
          <Button type="button" variant="ghost" size="sm" disabled={!value} onClick={() => choose(null)}>Clear</Button>
        </div>
      </PopoverContent>
    </Popover>
  )
}
