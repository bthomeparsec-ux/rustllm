export interface GlobalSpend {
  total_spend: number;
  total_requests: number;
  total_tokens: number;
}

export interface KeyInfo {
  key: string;
  alias: string;
  team_id: string | null;
  max_budget: number | null;
  spend: number;
  total_requests: number;
  rpm_limit: number | null;
  models: string[] | null;
  blocked: boolean;
}

export interface Deployment {
  deployment_id: string;
  model: string;
  provider: string;
  weight: number;
}

export interface ModelInfo {
  model_name: string;
  deployments: Deployment[];
}

export interface RequestLog {
  request_id: string;
  timestamp: number;
  key: string;
  alias: string | null;
  model: string;
  prompt_tokens: number;
  completion_tokens: number;
  cost: number;
  status: number;
  duration_ms: number;
  stream: boolean;
}

export interface Health {
  status: string;
  healthy?: boolean;
}

export interface AppState {
  masterKey: string;
  authed: boolean;
  view: View;
  autoRefresh: boolean;
}

export type View = "overview" | "keys" | "models" | "logs" | "playground";
