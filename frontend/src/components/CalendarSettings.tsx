"use client"

import { useEffect, useState, useCallback } from "react"
import { invoke } from "@tauri-apps/api/core"
import { CalendarClock, RefreshCw } from "lucide-react"
import { toast } from "sonner"
import { Switch } from "./ui/switch"

interface CalendarSettingsData {
  enabled: boolean
  ics_urls: string[]
  use_macos_calendar: boolean
  minutes_before: number[]
  prompt_at_start: boolean
  refresh_minutes: number
  auto_stop_silence_minutes: number
  auto_stop_after_meeting_end: boolean
}

interface CalendarEvent {
  uid: string
  title: string
  start: string
  end?: string | null
  meeting_url?: string | null
}

interface CalendarStatus {
  enabled: boolean
  feeds: number
  last_sync?: string | null
  last_error?: string | null
  upcoming: CalendarEvent[]
}

const fmtTime = (iso: string) =>
  new Date(iso).toLocaleString(undefined, { weekday: "short", hour: "2-digit", minute: "2-digit" })

export function CalendarSettings() {
  const [settings, setSettings] = useState<CalendarSettingsData | null>(null)
  const [urlsText, setUrlsText] = useState("")
  const [minutesText, setMinutesText] = useState("2")
  const [silenceText, setSilenceText] = useState("5")
  const [status, setStatus] = useState<CalendarStatus | null>(null)
  const [busy, setBusy] = useState(false)

  const loadStatus = useCallback(async () => {
    try {
      setStatus(await invoke<CalendarStatus>("calendar_get_status"))
    } catch (e) {
      console.error("calendar_get_status failed", e)
    }
  }, [])

  useEffect(() => {
    invoke<CalendarSettingsData>("calendar_get_settings")
      .then((s) => {
        setSettings(s)
        setUrlsText(s.ics_urls.join("\n"))
        setMinutesText(s.minutes_before.join(", "))
        setSilenceText(String(s.auto_stop_silence_minutes))
      })
      .catch((e) => console.error("calendar_get_settings failed", e))
    loadStatus()
  }, [loadStatus])

  const save = async (patch: Partial<CalendarSettingsData> = {}) => {
    if (!settings) return
    const next: CalendarSettingsData = {
      ...settings,
      ics_urls: urlsText.split(/\s+/).map((u) => u.trim()).filter(Boolean),
      minutes_before: minutesText
        .split(/[,\s]+/)
        .map((m) => parseInt(m, 10))
        .filter((m) => !isNaN(m)),
      auto_stop_silence_minutes: Math.max(0, parseInt(silenceText, 10) || 0),
      ...patch,
    }
    setBusy(true)
    try {
      const saved = await invoke<CalendarSettingsData>("calendar_set_settings", { settings: next })
      setSettings(saved)
      setUrlsText(saved.ics_urls.join("\n"))
      setMinutesText(saved.minutes_before.join(", "))
      setSilenceText(String(saved.auto_stop_silence_minutes))
      return saved
    } catch (e) {
      toast.error("Could not save calendar settings", { description: String(e) })
    } finally {
      setBusy(false)
    }
  }

  const saveAndSync = async (patch: Partial<CalendarSettingsData> = {}) => {
    const saved = await save(patch)
    if (!saved || (saved.ics_urls.length === 0 && !saved.use_macos_calendar)) return
    setBusy(true)
    try {
      const st = await invoke<CalendarStatus>("calendar_sync_now")
      setStatus(st)
      if (st.last_error) {
        toast.warning("Some calendars failed", { description: st.last_error })
      } else {
        toast.success(`Calendar connected: ${st.upcoming.length} upcoming meetings`)
      }
    } catch (e) {
      toast.error("Could not load calendar", { description: String(e) })
      loadStatus()
    } finally {
      setBusy(false)
    }
  }

  const toggleMacCalendar = async (on: boolean) => {
    if (on) {
      setBusy(true)
      try {
        const granted = await invoke<boolean>("calendar_request_macos_access")
        if (!granted) {
          toast.error("No access to Calendar", {
            description: "Allow Meetily in System Settings → Privacy & Security → Calendars, then try again.",
          })
          return
        }
      } catch (e) {
        toast.error("Could not request Calendar access", { description: String(e) })
        return
      } finally {
        setBusy(false)
      }
    }
    // One save with the patch: `settings` state is stale until the next render
    if (on) await saveAndSync({ use_macos_calendar: true })
    else await save({ use_macos_calendar: false })
  }

  if (!settings) return null

  return (
    <div className="space-y-6">
    <div className="bg-white rounded-lg border border-gray-200 p-6 shadow-sm space-y-4">
      <div>
        <h3 className="text-lg font-semibold text-gray-900 mb-2">Auto-stop recording</h3>
        <p className="text-sm text-gray-600">
          Meetily warns first and stops after a 60 second countdown, unless someone speaks or you click “Keep recording”.
        </p>
      </div>
      <label className="text-sm flex items-center gap-2">
        Stop after
        <input
          className="w-16 rounded-md border border-gray-300 px-2 py-1 text-sm"
          value={silenceText}
          onChange={(e) => setSilenceText(e.target.value)}
          onBlur={() => save()}
        />
        minutes without speech (0 = off)
      </label>
      <label className="text-sm flex items-center gap-2">
        <Switch
          checked={settings.auto_stop_after_meeting_end}
          disabled={busy || !settings.enabled}
          onCheckedChange={(auto_stop_after_meeting_end) => save({ auto_stop_after_meeting_end })}
        />
        Stop when the calendar meeting has ended and it goes quiet for a minute
        {!settings.enabled && <span className="text-gray-400">(needs calendar reminders)</span>}
      </label>
    </div>

    <div className="bg-white rounded-lg border border-gray-200 p-6 shadow-sm space-y-5">
      <div className="flex items-center justify-between">
        <div>
          <h3 className="text-lg font-semibold text-gray-900 mb-2 flex items-center gap-2">
            <CalendarClock className="w-5 h-5" /> Calendar reminders
          </h3>
          <p className="text-sm text-gray-600">
            Remind me to start recording before meetings from my calendar
          </p>
        </div>
        <Switch
          checked={settings.enabled}
          disabled={busy}
          onCheckedChange={(enabled) => save({ enabled })}
        />
      </div>

      {settings.enabled && (
        <>
          <label className="flex items-start gap-3">
            <Switch
              className="mt-0.5"
              checked={settings.use_macos_calendar}
              disabled={busy}
              onCheckedChange={toggleMacCalendar}
            />
            <span>
              <span className="font-medium block">Use macOS Calendar</span>
              <span className="text-sm text-gray-600">
                Reads meetings from accounts added in System Settings → Internet Accounts (works for work Google
                accounts where the secret iCal address is disabled). Nothing leaves this Mac.
              </span>
            </span>
          </label>

          <div>
            <div className="font-medium mb-1">Calendar ICS links (optional)</div>
            <div className="text-sm text-gray-600 mb-2">
              Google Calendar: Settings → your calendar → Integrate calendar → “Secret address in iCal format”.
              One link per line. Stored only on this Mac.
            </div>
            <textarea
              className="w-full h-20 rounded-md border border-gray-300 p-2 font-mono text-xs"
              placeholder="https://calendar.google.com/calendar/ical/.../private-.../basic.ics"
              value={urlsText}
              onChange={(e) => setUrlsText(e.target.value)}
              spellCheck={false}
            />
          </div>

          <div className="flex flex-wrap items-center gap-6">
            <label className="text-sm flex items-center gap-2">
              Remind
              <input
                className="w-20 rounded-md border border-gray-300 px-2 py-1 text-sm"
                value={minutesText}
                onChange={(e) => setMinutesText(e.target.value)}
              />
              min before
            </label>
            <label className="text-sm flex items-center gap-2">
              <Switch
                checked={settings.prompt_at_start}
                disabled={busy}
                onCheckedChange={(prompt_at_start) => save({ prompt_at_start })}
              />
              At start, ask again with a “Start recording” panel on top of other windows
            </label>
          </div>

          <button
            onClick={() => saveAndSync()}
            disabled={busy}
            className="flex items-center gap-2 px-3 py-2 text-sm border border-gray-300 rounded-md hover:bg-gray-50 transition-colors disabled:opacity-50"
          >
            <RefreshCw className={`w-4 h-4 ${busy ? "animate-spin" : ""}`} />
            Save and check calendar
          </button>

          {status && (
            <div className="p-4 border rounded-lg bg-gray-50 text-sm space-y-2">
              <div className="text-gray-600">
                {status.last_sync ? `Last sync: ${fmtTime(status.last_sync)}` : "Not synced yet"}
                {status.last_error && <span className="text-red-600"> · {status.last_error}</span>}
              </div>
              {status.upcoming.length > 0 ? (
                <ul className="space-y-1">
                  {status.upcoming.map((e) => (
                    <li key={e.uid + e.start} className="flex justify-between gap-4">
                      <span className="truncate">{e.title}</span>
                      <span className="text-gray-500 whitespace-nowrap">{fmtTime(e.start)}</span>
                    </li>
                  ))}
                </ul>
              ) : (
                status.last_sync && <div className="text-gray-500">No meetings in the next 36 hours</div>
              )}
            </div>
          )}
        </>
      )}
    </div>
    </div>
  )
}
