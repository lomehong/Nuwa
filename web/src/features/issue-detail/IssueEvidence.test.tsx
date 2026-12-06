import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import { ToastProvider } from "../../components/ui";
import { makeRun } from "../../test/msw";
import { IssueEvidence } from "./IssueEvidence";

const PACK = {
  run_id: "run-default",
  started_at_ms: 1_700_000_000_000,
  mode: "owner_trusted",
  trust_level: "owner_trusted",
  passed: false,
  reason: "candidate_red",
  sha256: "a".repeat(64),
  inputs_pin: "owner_manifest",
};

function renderEvidence(evidence: typeof PACK | null) {
  return render(
    <ToastProvider>
      <IssueEvidence
        run={makeRun({ evidence })}
        attempt={1}
        fingerprint="fp-detail-001"
      />
    </ToastProvider>,
  );
}

describe("IssueEvidence evidence pack", () => {
  it("renders trust badge, verdict, digest and download for a packed run", () => {
    renderEvidence(PACK);

    expect(screen.getByText("owner_trusted")).toBeInTheDocument();
    expect(screen.getByText(/拒绝：candidate_red/)).toBeInTheDocument();
    expect(screen.getByText("aaaaaaaaaaaa…")).toBeInTheDocument();
    const link = screen.getByRole("link", { name: "下载证据包" });
    expect(link).toHaveAttribute(
      "href",
      "/api/v1/issues/fp-detail-001/runs/run-default/evidence",
    );
    expect(link).toHaveAttribute("download", "evidence-run-default.json");
  });

  it("keeps the legacy verification block when the run has no pack", () => {
    renderEvidence(null);

    expect(screen.queryByRole("link", { name: "下载证据包" })).not.toBeInTheDocument();
    expect(screen.getByText("go test ./... ok")).toBeInTheDocument();
    expect(screen.getByText("通过")).toBeInTheDocument();
  });
});
