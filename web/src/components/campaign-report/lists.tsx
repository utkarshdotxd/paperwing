// SPDX-License-Identifier: AGPL-3.0-only

import type { Range } from "../../routes/campaign-model";
import type { CampaignSource } from "../../routes/campaign-source";
import { RecipientList } from "./recipients";

const TEXT = {
  bounced: "Addresses the email could not be delivered to, with the reason the receiving server gave.",
  complained: "People who marked this campaign's email as spam, as the mailbox provider reported it.",
  unsubscribed: "People who unsubscribed from this campaign's email.",
} as const;

/** The Bounces and Unsubscribes tabs: a sentence and the list. */
export function KindTab({
  ws,
  id,
  kind,
  range,
  source,
  canExport,
}: {
  ws: string;
  id: string;
  kind: keyof typeof TEXT;
  range: Range;
  source: CampaignSource;
  canExport: boolean;
}) {
  return (
    <>
      <p className="mt-4 text-fg-muted">{TEXT[kind]}</p>
      <RecipientList ws={ws} id={id} kind={kind} range={range} source={source} canExport={canExport} />
    </>
  );
}
