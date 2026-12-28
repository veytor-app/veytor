// A job that is open for applications, created through the API as a recruiter and approved by a manager.

import type { components } from "../../src/lib/api-types.gen";
import type { AppDriver } from "./app-test";
import { expect } from "./app-test";
import { type CreatedUser, signInAs } from "./team-api";

type Schema = components["schemas"];

export async function openJob(
  app: AppDriver,
  unit: string,
  recruiter: CreatedUser,
  approver: CreatedUser,
  openings?: Schema["OpeningRequest"][],
  language?: Schema["CreateJob"]["language"],
  overrides?: Partial<Schema["CreateJob"]>,
) {
  const { page } = app;
  const origin = app.monitor.appOrigin;
  const headers = { Origin: origin };
  const jobs = new URL(`v1/business-units/${unit}/jobs`, app.monitor.apiBase).toString();
  await signInAs(page, origin, recruiter);
  app.signedIn();
  const draft = {
    title: "Pipeline test role",
    contract_type: "clt",
    location_city: "Campinas",
    location_subdivision_code: "BR-SP",
    description: "Build reliable software for the recruiting team.",
    requirements_json: { criteria: [{ name: "Software development", weight: 100 }] },
    ...(openings ? { openings } : {}),
    ...(language ? { language } : {}),
    ...overrides,
  } satisfies Schema["CreateJob"];
  const created = await page.request.post(jobs, { headers, data: draft });
  expect(created.status(), "create pipeline job").toBe(201);
  const { id }: Schema["JobBody"] = await created.json();
  const url = `${jobs}/${id}`;
  const submitted = await page.request.post(`${url}/submit`, { headers });
  expect(submitted.status(), "submit the ready job").toBe(200);
  const submittedJob: Schema["JobBody"] = await submitted.json();
  const approvalId = submittedJob.pending_approval?.id;
  expect(approvalId, "approval ID").toBeTruthy();
  await signInAs(page, origin, approver);
  const approval = await page.request.post(`${url}/approve`, { headers, data: { approval_id: approvalId } });
  expect(approval.status(), "approve the pipeline job").toBe(200);
  await signInAs(page, origin, recruiter);
  const stageResponse = await page.request.get(`${url}/stages`);
  expect(stageResponse.status()).toBe(200);
  const pipeline: Schema["PipelineStages"] = await stageResponse.json();
  const stage = (key: Schema["PipelineStageDefaultKey"]) => {
    const match = pipeline.items.find((item) => item.default_key === key);
    if (!match) throw new Error(`Job has no ${key} stage.`);
    return match.id;
  };
  return { id, url, path: `/jobs/${id}/pipeline`, stage };
}
