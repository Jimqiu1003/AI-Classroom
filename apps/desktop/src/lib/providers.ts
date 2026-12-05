export const defaults = {
  DeepSeek: "deepseek-flash",
  OpenCode: "gpt-6-luna",
  "OpenCode Go": "deepseek-v4.1-flash",
  OpenAI: "gpt-4.1-mini",
};
export type Provider = keyof typeof defaults;

export const providerLabel = (provider: Provider | "DashScope") =>
  provider === "DashScope" ? "阿里云百炼" : provider === "OpenCode" ? "OpenCode Console" : provider;

export const usageLabels: Record<string, string> = {
  rolling: "5 小时",
  weekly: "本周",
  monthly: "本月",
};

export const attemptReason: Record<string, string> = {
  pre_send: "请求未发出",
  rejected: "服务端明确拒绝",
  ambiguous: "结果未知（超时或连接中断，可能已计费）",
  result_unusable: "服务端已完成但结果不可用（已产生费用）",
  worker_lost: "处理进程中断（可能已计费）",
};
