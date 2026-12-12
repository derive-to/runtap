export type Account = { id: string; label: string; provider: string; oauth?: unknown; grants?: string[] };
export type OAuth = {
  version: string;
  configuration: string;
  registration_endpoint: string | null;
  origin: string;
  provider: string;
  profile_endpoint: string | null;
  grant: string;
  scopes: string[];
  accounts: Account[];
  token_endpoint?: string;
  server?: { authorizationEndpoint: string; tokenEndpoint: string };
  redirect_uri?: string;
  automatic?: boolean;
  clients?: { id: string; label: string }[];
};
