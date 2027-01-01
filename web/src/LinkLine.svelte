<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
<!-- A guest link: its address, what it allows, and whether it is open now. -->
<script lang="ts">
  import { atServer, type Link } from "./lib/api";
  import { t } from "./lib/i18n.svelte";
  import { rule } from "./lib/links";

  let { link, title, onrevoke }: { link: Link; /** What it leads to, if that is not plain. */ title?: string; onrevoke: () => void } =
    $props();

  /** A server knows the whole address of a link; one's own program only its path. */
  const address = $derived(atServer ? location.origin + link.path : link.path);
  /** The day it ends by the rules, if that is before its own last day: the moment before the end is in it. */
  const ends = $derived(link.ends ? new Date(link.ends - 1).toISOString().slice(0, 10) : null);
  const earlier = $derived(ends && (!link.expires || ends < link.expires) ? ends : null);
</script>

<span>
  {#if title}<strong>{title}</strong> ·{/if}
  <code class="path">{address}</code>
  · {link.revision ? t("link.exactly") : t("link.current")}
  {#if link.expires}· {t("link.until", { day: link.expires })}{/if}
  {#if link.password}· {t("link.password")}{/if}
  {#if link.download}· {t("link.download")}{/if}
  {#if link.closed_by}
    · <strong>{t("link.closedBy", { rule: rule(link.closed_by) })}</strong>
  {:else if link.in_bin && !link.open}
    · <strong>{t("link.inBin")}</strong>
  {:else if !link.open}
    · <strong>{t("link.ended")}</strong>
  {:else}
    {#if earlier}· {t("link.endsEarlier", { day: earlier })}{/if}
    {#if link.download && !link.may_download}· {t("link.noDownload")}{/if}
  {/if}
</span>
<button class="link small" onclick={onrevoke}>{t("link.revoke")}</button>

<style>
  .path {
    overflow-wrap: anywhere;
  }
</style>
