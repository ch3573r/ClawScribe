import Image from "next/image";
import { Button } from "@/components/ui/button";
import { SettingsCard, SettingsRow, SettingsStack, StatusText } from "@/components/ui/settings-layout";
import { openExternal } from "@/lib/openExternal";
import { UpdateChannelSettings } from "./UpdateChannelSettings";
import { useUpdateCheckContext } from "./UpdateCheckProvider";

export function About({ compact = false }: { compact?: boolean }) {
  const { currentVersion, pendingProviderTools } = useUpdateCheckContext();
  return (
    <SettingsStack>
      <SettingsCard>
        <div className="flex items-center gap-4 px-5 py-4">
          <Image src="/brand/clawscribe-icon-64.png" alt="" width={48} height={48} className="rounded-md" />
          <div className="min-w-0">
            <p className="font-semibold">ClawScribe{currentVersion ? ` ${currentVersion}` : ""}</p>
            <p className="mt-1 text-sm text-muted-foreground">Local meeting recording, transcription and summaries.</p>
          </div>
        </div>
        <UpdateChannelSettings id={compact ? "about-dialog-prerelease" : "about-settings-prerelease"} />
        <SettingsRow title="Provider tools" description="Review the copies of Codex, Claude Code and Antigravity that ClawScribe installed.">
          {pendingProviderTools > 0 && <StatusText tone="warning">{pendingProviderTools === 1 ? "1 needs attention" : `${pendingProviderTools} need attention`}</StatusText>}
          <Button type="button" variant="outline" size="sm" onClick={() => window.dispatchEvent(new Event('review-provider-updates'))}>Provider updates</Button>
        </SettingsRow>
      </SettingsCard>
      <SettingsCard title="Licensing and bundled software">
        <SettingsRow title="ClawScribe" description="Copyright © 2026 ch3573r. Based on Meetily Community Edition 0.4.0, copyright Zackriya Solutions and contributors. Both are MIT licensed." />
        <SettingsRow title="Third-party software" description="The installation folder contains license texts and source information. FFmpeg runs separately under the GNU LGPL.">
          <Button type="button" variant="outline" size="sm" onClick={() => void openExternal('https://github.com/ch3573r/ClawScribe/blob/main/THIRD_PARTY_NOTICES.md')}>View notices</Button>
        </SettingsRow>
        <SettingsRow title="Optional command-line tools" description="Choose Codex, Claude Code or Antigravity in Summary settings to check for a local installation. ClawScribe can download a verified Windows copy on request." />
      </SettingsCard>
    </SettingsStack>
  );
}
