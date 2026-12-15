export type Audience = { type: "private" | "everyone" } | { type: "groups"; groups: string[] };
export type ClientAccess = {
  resource: string;
  profile_origin: string | null;
  scopes: string[];
  audience: Audience;
};
export type ProviderClient = {
  id: string;
  label: string;
  issuer: string;
  access: ClientAccess[];
  redirect_uri: string;
  can_manage: boolean;
  automatic: boolean;
  client_id: string;
  registration: string;
  authentication: string;
  revision: number;
};
export const registry = "/api/provider-oauth/clients";
