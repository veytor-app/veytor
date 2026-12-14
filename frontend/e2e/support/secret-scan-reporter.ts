/**
 * Fails a run whose output holds a secret: the remote E2E password (`target.ts`). It reads every
 * test's errors, steps, output, and in-memory attachments, then every file the run wrote (videos,
 * screenshots, error context, the JSON report). An archive such as a trace cannot be read, so any
 * archive counts as a leak: a remote run records none. Findings name the place, never the value.
 *
 * List it after every reporter that writes files: Playwright calls `onEnd` in order.
 */

import type {
  FullConfig,
  FullResult,
  Reporter,
  TestCase,
  TestError,
  TestResult,
  TestStep,
} from "@playwright/test/reporter";

import { readVariableValues } from "./target";
import { readdirSync, readFileSync, statSync } from "node:fs";
import { dirname, join, resolve } from "node:path";

export type SecretScanOptions = {
  /** The environment variable that holds the secret. */
  variable: string;
  /** Extra files or directories to scan, relative to the config file. Each project's output directory is always scanned. */
  paths?: string[];
};

/** Files whose content is compressed, so a byte search cannot prove the secret is absent. */
const ARCHIVE = /\.(zip|gz|br|trace)$/i;

/** Every file under `path`, or `path` itself when it is a file. A missing path has none. */
function filesUnder(path: string): string[] {
  let stat: ReturnType<typeof statSync>;
  try {
    stat = statSync(path);
  } catch {
    return [];
  }
  if (!stat.isDirectory()) {
    return [path];
  }
  return readdirSync(path).flatMap((entry) => filesUnder(join(path, entry)));
}

export default class SecretScanReporter implements Reporter {
  /** The password under each name it is set as (ADR 0019): the current and legacy values can differ. */
  private readonly secrets: Buffer[];
  private readonly extraPaths: string[];
  private scanRoots: string[] = [];
  readonly leaks: string[] = [];

  constructor({ variable, paths = [] }: SecretScanOptions, env: NodeJS.ProcessEnv = process.env) {
    this.secrets = readVariableValues(env, variable).map((value) => Buffer.from(value, "utf8"));
    this.extraPaths = paths;
  }

  printsToStdio(): boolean {
    return false;
  }

  onBegin(config: FullConfig): void {
    const base = config.configFile ? dirname(config.configFile) : config.rootDir;
    this.scanRoots = [
      ...new Set([
        ...config.projects.map((project) => project.outputDir),
        ...this.extraPaths.map((p) => resolve(base, p)),
      ]),
    ];
  }

  private check(text: string | Buffer | undefined, where: string): void {
    if (text === undefined) {
      return;
    }
    const bytes = Buffer.from(text);
    if (this.secrets.some((secret) => bytes.includes(secret))) {
      this.leaks.push(where);
    }
  }

  private checkError(error: TestError, where: string): void {
    this.check(error.message, `${where}: error message`);
    this.check(error.stack, `${where}: error stack`);
    this.check(error.snippet, `${where}: error snippet`);
    this.check(error.value, `${where}: thrown value`);
    if (error.cause) {
      this.checkError(error.cause, where);
    }
  }

  private checkSteps(steps: TestStep[], where: string): void {
    for (const step of steps) {
      this.check(step.title, `${where}: step title`);
      if (step.error) {
        this.checkError(step.error, `${where}: step "${step.titlePath().join(" > ")}"`);
      }
      this.checkSteps(step.steps, where);
    }
  }

  onStdOut(chunk: string | Buffer, test?: TestCase): void {
    this.check(chunk, `stdout${test ? ` of "${test.title}"` : ""}`);
  }

  onStdErr(chunk: string | Buffer, test?: TestCase): void {
    this.check(chunk, `stderr${test ? ` of "${test.title}"` : ""}`);
  }

  onTestEnd(test: TestCase, result: TestResult): void {
    const where = `"${test.titlePath().join(" > ")}"`;
    for (const error of result.errors) {
      this.checkError(error, where);
    }
    this.checkSteps(result.steps, where);
    for (const annotation of [...test.annotations, ...result.annotations]) {
      this.check(annotation.description, `${where}: annotation ${annotation.type}`);
    }
    for (const attachment of result.attachments) {
      this.check(attachment.body, `${where}: attachment ${attachment.name}`);
    }
  }

  onError(error: TestError): void {
    this.checkError(error, "run");
  }

  /** Scans the files the run wrote; a leak, or an archive it cannot read, fails the run. */
  scanFiles(): void {
    for (const file of this.scanRoots.flatMap(filesUnder)) {
      if (ARCHIVE.test(file)) {
        this.leaks.push(`${file}: an archive the scan cannot read`);
      } else {
        this.check(readFileSync(file), file);
      }
    }
  }

  async onEnd(_result: FullResult): Promise<{ status?: FullResult["status"] } | undefined> {
    if (this.secrets.length === 0) {
      return undefined;
    }
    this.scanFiles();
    if (this.leaks.length === 0) {
      process.stdout.write(`Secret scan: the password is in no output of this run (${this.scanRoots.join(", ")}).\n`);
      return undefined;
    }
    process.stderr.write(
      `Secret scan FAILED: the password appears in:\n${this.leaks.map((l) => `  - ${l}`).join("\n")}\n`,
    );
    return { status: "failed" };
  }
}
