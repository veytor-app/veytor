import { createContext, useState } from "react";

import type { ConsentPurpose, ConsentReceipt } from "@/lib/portal";

type Receipts = Partial<Record<ConsentPurpose, ConsentReceipt | null>>;

export const PhoneReceipts = createContext<{
  receipts: Receipts;
  record: (reference: string, purpose: ConsentPurpose, receipt: ConsentReceipt | null) => void;
} | null>(null);

// The overview outlives the error screen. Keep grants only in this mount and
// discard them before rendering a different session, even for the same candidate.
export function usePhoneReceipts(session: string | null | undefined) {
  const [saved, setSaved] = useState<{ session: string | null; receipts: Receipts }>({ session: null, receipts: {} });
  // Undefined means the read is pending or unavailable. Null means signed out.
  if (session !== undefined && session !== saved.session) {
    setSaved({ session, receipts: {} });
  }
  function record(reference: string, purpose: ConsentPurpose, receipt: ConsentReceipt | null) {
    setSaved((current) =>
      current.session === reference
        ? { session: reference, receipts: { ...current.receipts, [purpose]: receipt } }
        : current,
    );
  }
  return { receipts: saved.receipts, record };
}
