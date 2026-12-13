export type Audience = { type: "private" | "everyone" } | { type: "groups"; groups: string[] };
export type ProviderClient = {
  id: string;
  label: string;
  issuer: string;
  resource: string;
  additional_origins: string[];
  scopes: string[];
  redirect_uri: string;
  can_manage: boolean;
  automatic: boolean;
  client_id: string;
  authentication: string;
  audience: Audience;
  revision: number;
};
export const registry = "/api/provider-oauth/clients";
