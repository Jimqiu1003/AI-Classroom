import type { ManualSegment } from "./ManualLessonTools";
import type { Provider } from "./lib/providers";

export type RemovedLesson = { id: string; title?: string | null; removed_at: string };
export type Asset = {
  storage?: "owned" | "external";
  id: string;
  name: string;
  path: string;
  kind: string;
  size: number;
};
export type Row = {
  preview?: string;
  uncertain?: boolean;
  text: string;
  start?: number;
  end?: number;
  page?: number;
};
export type Note = { kind: string; text: string; source: number };
export type StudyNote = {
  text: string;
  sources: string[];
  kind?: string;
  topic?: string;
  schema_version?: number;
};
export type Speaker = { start: number; end: number; speaker: string };
export type Lesson = {
  summary?: StudyNote[];
  summary_version?: number;
  manual_notes?: string;
  manual_transcripts?: Record<string, ManualSegment[]>;
  summary_dirty?: boolean;
  summary_sources?: Record<string, Note[]>;
  note_versions?: { summary: StudyNote[]; created_at?: string | null; sources?: Record<string, Note[]> }[];
  id: string;
  title: string;
  course: string;
  date: string;
  status: string;
  queued?: boolean;
  job_priority?: number;
  archived_at?: string | null;
  active_step?: string;
  assets: Asset[];
  results: Record<string, unknown>;
  edits: Record<string, string>;
};
export type StorageCandidate = { path: string; kind: "existing" | "empty" };
/** One recorded cloud execution. `unknown` means nobody can prove whether the
 * provider ran it, so only the user may decide what happens next. */
export type CloudAttempt = {
  attempt_id: string | null;
  attempt_no: number;
  retry_of: string | null;
  stage: string;
  provider: string | null;
  model: string | null;
  state:
    | "pending"
    | "succeeded"
    | "failed"
    | "unknown"
    | "abandoned"
    /** 已确认“上次计费了但结果不可用，可以再花一次”。 */
    | "acknowledged";
  error_class: string | null;
  error_http: number | null;
  sent_at: string;
  finished_at: string | null;
  text_chars: number | null;
  images: number | null;
};
export type Catalog = {
  storage?: { pending?: string; message?: string; overridden?: boolean };
  /** 模型库位置。`message` 非空表示模型还在课堂库内，建议迁移到共享位置。 */
  model_store?: { root?: string; message?: string | null };
  courses: string[];
  root: string;
  lessons: Lesson[];
  version?: string;
};
export type GoUsage = Record<
  string,
  { percent: number; status: string; resetsAt?: string }
>;
export type ModelChecks = {
  modelDir: string;
  python: string;
  models: { name: string; status: string; detail: string }[];
  packages: Record<string, boolean>;
  ollama: boolean | null;
};
export type LessonTab = "笔记" | "转录" | "资料";
export type Attachment = { ref: [string, string, number]; preview: string };
export type Route = {
  provider: Provider;
  model: string;
  protocol: string | undefined;
  reuse_console: boolean;
} | {
  provider: "DashScope";
  model: string;
  asr_model: string;
  region: string;
  workspace: string;
  connection: string;
};
export type ExternalSources = {
  lesson?: string;
  key: string;
  outcomes: Record<string, string | null>;
  error?: string;
};
export type CopyStatus = { lesson: string; message: string } | null;
export type Editing = { key: string; value: string } | null;
export type SourceRef = { asset: string; row: number } | null;
export type AttachmentDraft = Attachment | null;
export type ProcessingSignal = {
  lesson: string;
  asset: string;
  covered: number;
  duration: number;
} | null;
