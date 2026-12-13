-- Host configuration, version 1. Every reference stays within a profile.

CREATE TABLE runtap.access_groups (
    profile text NOT NULL REFERENCES runtap.profiles(id),
    "id" text NOT NULL,
    "name" text NOT NULL,
    PRIMARY KEY (profile, "id"),
    UNIQUE (profile, "name") DEFERRABLE INITIALLY DEFERRED
);

CREATE TABLE runtap.account_links (
    profile text NOT NULL REFERENCES runtap.profiles(id),
    "app" text NOT NULL,
    "slot" text NOT NULL,
    "subject" text NOT NULL,
    "account" text NOT NULL,
    PRIMARY KEY (profile, "app", "slot", "subject", "account")
);

CREATE TABLE runtap.agent_grants (
    profile text NOT NULL REFERENCES runtap.profiles(id),
    "id" text NOT NULL,
    "token_hash" bytea NOT NULL,
    "subject" text NOT NULL,
    "audience" text NOT NULL,
    "transport" text NOT NULL,
    "expires_at" bigint NOT NULL,
    "schedule" bigint NOT NULL,
    "read" bigint NOT NULL,
    "subscribe" bigint NOT NULL,
    PRIMARY KEY (profile, "id"),
    UNIQUE (profile, "token_hash") DEFERRABLE INITIALLY DEFERRED
);

CREATE TABLE runtap.app_access (
    profile text NOT NULL REFERENCES runtap.profiles(id),
    "app" text NOT NULL,
    "subject" text NOT NULL,
    "editor" bigint NOT NULL,
    PRIMARY KEY (profile, "app", "subject")
);

CREATE TABLE runtap.app_group_access (
    profile text NOT NULL REFERENCES runtap.profiles(id),
    "app" text NOT NULL,
    "group_id" text NOT NULL,
    "editor" bigint NOT NULL,
    PRIMARY KEY (profile, "app", "group_id")
);

CREATE TABLE runtap.approval_destinations (
    profile text NOT NULL REFERENCES runtap.profiles(id),
    "id" text NOT NULL,
    "snapshot" text NOT NULL,
    PRIMARY KEY (profile, "id")
);

CREATE TABLE runtap.apps (
    profile text NOT NULL REFERENCES runtap.profiles(id),
    "app" text NOT NULL,
    "owner" text NOT NULL,
    "name" text,
    "everyone" bigint NOT NULL,
    PRIMARY KEY (profile, "app"),
    UNIQUE (profile, "name") DEFERRABLE INITIALLY DEFERRED
);

CREATE TABLE runtap.cli_refresh_retries (
    profile text NOT NULL REFERENCES runtap.profiles(id),
    "session" text NOT NULL,
    "previous_hash" bytea NOT NULL,
    "expires_at" bigint NOT NULL,
    PRIMARY KEY (profile, "session"),
    UNIQUE (profile, "previous_hash") DEFERRABLE INITIALLY DEFERRED
);

CREATE TABLE runtap.cli_sessions (
    profile text NOT NULL REFERENCES runtap.profiles(id),
    "id" text NOT NULL,
    "subject" text NOT NULL,
    "scope" text NOT NULL,
    "access_hash" bytea NOT NULL,
    "access_expires_at" bigint NOT NULL,
    "refresh_hash" bytea NOT NULL,
    "refresh_expires_at" bigint NOT NULL,
    PRIMARY KEY (profile, "id"),
    UNIQUE (profile, "refresh_hash") DEFERRABLE INITIALLY DEFERRED,
    UNIQUE (profile, "access_hash") DEFERRABLE INITIALLY DEFERRED
);

CREATE TABLE runtap.deploy_tokens (
    profile text NOT NULL REFERENCES runtap.profiles(id),
    "hash" bytea NOT NULL,
    "app" text NOT NULL,
    "subject" text NOT NULL,
    "label" text NOT NULL,
    "expires_at" bigint NOT NULL,
    "scope" text NOT NULL,
    PRIMARY KEY (profile, "hash")
);

CREATE TABLE runtap.grant_app_access (
    profile text NOT NULL REFERENCES runtap.profiles(id),
    "grant_id" text NOT NULL,
    "app" text NOT NULL,
    "mode" text NOT NULL,
    PRIMARY KEY (profile, "grant_id", "app")
);

CREATE TABLE runtap.group_members (
    profile text NOT NULL REFERENCES runtap.profiles(id),
    "group_id" text NOT NULL,
    "subject" text NOT NULL,
    PRIMARY KEY (profile, "group_id", "subject")
);

CREATE TABLE runtap.hosted_invites (
    profile text NOT NULL REFERENCES runtap.profiles(id),
    "subject" text NOT NULL,
    "digest" bytea NOT NULL,
    "expires_at" bigint NOT NULL,
    "inviter" text,
    PRIMARY KEY (profile, "subject"),
    UNIQUE (profile, "digest") DEFERRABLE INITIALLY DEFERRED
);

CREATE TABLE runtap.hosted_oidc_identities (
    profile text NOT NULL REFERENCES runtap.profiles(id),
    "issuer" text NOT NULL,
    "subject" text NOT NULL,
    "user" text NOT NULL,
    PRIMARY KEY (profile, "issuer", "subject"),
    UNIQUE (profile, "user") DEFERRABLE INITIALLY DEFERRED
);

CREATE TABLE runtap.hosted_sessions (
    profile text NOT NULL REFERENCES runtap.profiles(id),
    "digest" bytea NOT NULL,
    "subject" text NOT NULL,
    "expires_at" bigint NOT NULL,
    "device" text NOT NULL,
    PRIMARY KEY (profile, "digest")
);

CREATE TABLE runtap.hosted_users (
    profile text NOT NULL REFERENCES runtap.profiles(id),
    "id" text NOT NULL,
    "label" text NOT NULL,
    "operator" bigint NOT NULL,
    "administrator" bigint NOT NULL,
    "sign_in_hash" bytea,
    "revoked_at" bigint,
    PRIMARY KEY (profile, "id"),
    UNIQUE (profile, "sign_in_hash") DEFERRABLE INITIALLY DEFERRED
);

CREATE TABLE runtap.instance_identity (
    profile text NOT NULL REFERENCES runtap.profiles(id),
    "id" bigint NOT NULL,
    "name" text NOT NULL,
    "slug" text NOT NULL,
    "icon" bytea,
    "icon_version" bigint NOT NULL,
    PRIMARY KEY (profile, "id")
);

CREATE TABLE runtap.mcp_approvals (
    profile text NOT NULL REFERENCES runtap.profiles(id),
    "id" text NOT NULL,
    "owner" text NOT NULL,
    "grant_id" text NOT NULL,
    "app" text NOT NULL,
    "tool" text NOT NULL,
    "version" text NOT NULL,
    "input" text NOT NULL,
    "state" text NOT NULL,
    "created_at" bigint NOT NULL,
    "result" text,
    "program" text,
    PRIMARY KEY (profile, "id")
);

CREATE TABLE runtap.native_oauth_accounts (
    profile text NOT NULL REFERENCES runtap.profiles(id),
    "account" text NOT NULL,
    PRIMARY KEY (profile, "account")
);

CREATE TABLE runtap.oauth_account_access (
    profile text NOT NULL REFERENCES runtap.profiles(id),
    "client_id" text NOT NULL,
    "app" text NOT NULL,
    "account" text NOT NULL,
    PRIMARY KEY (profile, "client_id", "app", "account")
);

CREATE TABLE runtap.oauth_account_links (
    profile text NOT NULL REFERENCES runtap.profiles(id),
    "app" text NOT NULL,
    "slot" text NOT NULL,
    "subject" text NOT NULL,
    "account" text NOT NULL,
    "provider" text NOT NULL,
    PRIMARY KEY (profile, "app", "slot", "subject", "account")
);

CREATE TABLE runtap.oauth_account_policies (
    profile text NOT NULL REFERENCES runtap.profiles(id),
    "client_id" text NOT NULL,
    PRIMARY KEY (profile, "client_id")
);

CREATE TABLE runtap.oauth_client_app_scope (
    profile text NOT NULL REFERENCES runtap.profiles(id),
    "client_id" text NOT NULL,
    "app" text NOT NULL,
    "mode" text NOT NULL,
    PRIMARY KEY (profile, "client_id", "app")
);

CREATE TABLE runtap.oauth_clients (
    profile text NOT NULL REFERENCES runtap.profiles(id),
    "id" text NOT NULL,
    "owner" text NOT NULL,
    "name" text NOT NULL,
    "redirect_uri" text NOT NULL,
    "tools" text NOT NULL,
    "schedule" bigint NOT NULL,
    "read" bigint NOT NULL,
    "subscribe" bigint NOT NULL,
    "selection" text,
    "workspace" bigint NOT NULL,
    "epoch" bigint NOT NULL,
    PRIMARY KEY (profile, "id")
);

CREATE TABLE runtap.oauth_consent_revision (
    profile text NOT NULL REFERENCES runtap.profiles(id),
    "account" text NOT NULL,
    "revision" bigint NOT NULL,
    PRIMARY KEY (profile, "account")
);

CREATE TABLE runtap.oauth_grant_sessions (
    profile text NOT NULL REFERENCES runtap.profiles(id),
    "grant_id" text NOT NULL,
    "client_id" text NOT NULL,
    "access_expires_at" bigint NOT NULL,
    "access_hash" bytea NOT NULL,
    "refresh_hash" bytea NOT NULL,
    "rotations" bigint NOT NULL,
    "previous_refresh_hash" bytea,
    PRIMARY KEY (profile, "grant_id"),
    UNIQUE (profile, "refresh_hash") DEFERRABLE INITIALLY DEFERRED,
    UNIQUE (profile, "access_hash") DEFERRABLE INITIALLY DEFERRED
);

CREATE TABLE runtap.oauth_refresh_history (
    profile text NOT NULL REFERENCES runtap.profiles(id),
    "token_hash" bytea NOT NULL,
    "consumed_at" bigint NOT NULL,
    "grant_id" text NOT NULL,
    PRIMARY KEY (profile, "token_hash")
);

CREATE TABLE runtap.pending_apps (
    profile text NOT NULL REFERENCES runtap.profiles(id),
    "app" text NOT NULL,
    "stage" text NOT NULL,
    PRIMARY KEY (profile, "app")
);

CREATE TABLE runtap.provider_account_health (
    profile text NOT NULL REFERENCES runtap.profiles(id),
    "app" text NOT NULL,
    "slot" text NOT NULL,
    "account" text NOT NULL,
    "version" text NOT NULL,
    "binding" text NOT NULL,
    "checked_at" bigint NOT NULL,
    "state" text NOT NULL,
    "display_name" text,
    PRIMARY KEY (profile, "app", "slot", "account")
);

CREATE TABLE runtap.provider_accounts (
    profile text NOT NULL REFERENCES runtap.profiles(id),
    "id" text NOT NULL,
    "owner" text NOT NULL,
    "provider" text NOT NULL,
    "label" text NOT NULL,
    "nonce" bytea NOT NULL,
    "ciphertext" bytea NOT NULL,
    PRIMARY KEY (profile, "id")
);

CREATE TABLE runtap.provider_oauth_automatic_clients (
    profile text NOT NULL REFERENCES runtap.profiles(id),
    "client" text NOT NULL,
    PRIMARY KEY (profile, "client")
);

CREATE TABLE runtap.provider_oauth_client_groups (
    profile text NOT NULL REFERENCES runtap.profiles(id),
    "client" text NOT NULL,
    "group_id" text NOT NULL,
    PRIMARY KEY (profile, "client", "group_id")
);

CREATE TABLE runtap.provider_oauth_client_origins (
    profile text NOT NULL REFERENCES runtap.profiles(id),
    "client" text NOT NULL,
    "origin" text NOT NULL,
    PRIMARY KEY (profile, "client", "origin")
);

CREATE TABLE runtap.provider_oauth_clients (
    profile text NOT NULL REFERENCES runtap.profiles(id),
    "id" text NOT NULL,
    "owner" text NOT NULL,
    "label" text NOT NULL,
    "issuer" text NOT NULL,
    "authorize" text NOT NULL,
    "token" text NOT NULL,
    "client_id" text NOT NULL,
    "auth_method" text NOT NULL,
    "resource" text NOT NULL,
    "scopes" text NOT NULL,
    "nonce" bytea,
    "ciphertext" bytea,
    "audience" text NOT NULL,
    "revision" bigint NOT NULL,
    PRIMARY KEY (profile, "id"),
    UNIQUE (profile, "owner", "issuer", "authorize", "token", "resource", "client_id") DEFERRABLE INITIALLY DEFERRED
);

CREATE TABLE runtap.provider_oauth_grants (
    profile text NOT NULL REFERENCES runtap.profiles(id),
    "account" text NOT NULL,
    "provider" text NOT NULL,
    "nonce" bytea NOT NULL,
    "ciphertext" bytea NOT NULL,
    PRIMARY KEY (profile, "account", "provider")
);

CREATE TABLE runtap.remote_connectors (
    profile text NOT NULL REFERENCES runtap.profiles(id),
    "app" text NOT NULL,
    "url" text NOT NULL,
    "oauth" text,
    "tools" text NOT NULL,
    "revision" bigint NOT NULL,
    PRIMARY KEY (profile, "app")
);

CREATE TABLE runtap.retired_apps (
    profile text NOT NULL REFERENCES runtap.profiles(id),
    "app" text NOT NULL,
    "owner" text NOT NULL,
    "cleanup_done" bigint NOT NULL,
    "provider_cleanup" bigint NOT NULL,
    PRIMARY KEY (profile, "app")
);

CREATE TABLE runtap.tool_access (
    profile text NOT NULL REFERENCES runtap.profiles(id),
    "grant_id" text NOT NULL,
    "app" text NOT NULL,
    "tool" text NOT NULL,
    PRIMARY KEY (profile, "grant_id", "app", "tool")
);

CREATE TABLE runtap.vault_check (
    profile text NOT NULL REFERENCES runtap.profiles(id),
    "singleton" bigint NOT NULL,
    "nonce" bytea NOT NULL,
    "ciphertext" bytea NOT NULL,
    PRIMARY KEY (profile, "singleton")
);

CREATE TABLE runtap.workspace_apps (
    profile text NOT NULL REFERENCES runtap.profiles(id),
    "grant_id" text NOT NULL,
    "app" text NOT NULL,
    "version" text NOT NULL,
    "maintenance" bigint NOT NULL,
    PRIMARY KEY (profile, "grant_id", "app")
);

CREATE TABLE runtap.workspace_grants (
    profile text NOT NULL REFERENCES runtap.profiles(id),
    "grant_id" text NOT NULL,
    PRIMARY KEY (profile, "grant_id")
);

ALTER TABLE runtap.account_links ADD FOREIGN KEY (profile, "account")
    REFERENCES runtap.provider_accounts(profile, "id") DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE runtap.account_links ADD FOREIGN KEY (profile, "app")
    REFERENCES runtap.apps(profile, "app") DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE runtap.app_access ADD FOREIGN KEY (profile, "app")
    REFERENCES runtap.apps(profile, "app") DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE runtap.app_group_access ADD FOREIGN KEY (profile, "group_id")
    REFERENCES runtap.access_groups(profile, "id") DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE runtap.app_group_access ADD FOREIGN KEY (profile, "app")
    REFERENCES runtap.apps(profile, "app") DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE runtap.approval_destinations ADD FOREIGN KEY (profile, "id")
    REFERENCES runtap.mcp_approvals(profile, "id") DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE runtap.cli_refresh_retries ADD FOREIGN KEY (profile, "session")
    REFERENCES runtap.cli_sessions(profile, "id") DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE runtap.deploy_tokens ADD FOREIGN KEY (profile, "app")
    REFERENCES runtap.apps(profile, "app") DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE runtap.grant_app_access ADD FOREIGN KEY (profile, "app")
    REFERENCES runtap.apps(profile, "app") DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE runtap.grant_app_access ADD FOREIGN KEY (profile, "grant_id")
    REFERENCES runtap.agent_grants(profile, "id") DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE runtap.group_members ADD FOREIGN KEY (profile, "group_id")
    REFERENCES runtap.access_groups(profile, "id") DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE runtap.hosted_invites ADD FOREIGN KEY (profile, "inviter")
    REFERENCES runtap.hosted_users(profile, "id") DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE runtap.hosted_invites ADD FOREIGN KEY (profile, "subject")
    REFERENCES runtap.hosted_users(profile, "id") DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE runtap.hosted_oidc_identities ADD FOREIGN KEY (profile, "user")
    REFERENCES runtap.hosted_users(profile, "id") DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE runtap.hosted_sessions ADD FOREIGN KEY (profile, "subject")
    REFERENCES runtap.hosted_users(profile, "id") DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE runtap.native_oauth_accounts ADD FOREIGN KEY (profile, "account")
    REFERENCES runtap.provider_accounts(profile, "id") DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE runtap.oauth_account_access ADD FOREIGN KEY (profile, "account")
    REFERENCES runtap.provider_accounts(profile, "id") DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE runtap.oauth_account_access ADD FOREIGN KEY (profile, "app")
    REFERENCES runtap.apps(profile, "app") DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE runtap.oauth_account_access ADD FOREIGN KEY (profile, "client_id")
    REFERENCES runtap.oauth_account_policies(profile, "client_id") DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE runtap.oauth_account_links ADD FOREIGN KEY (profile, "account", "provider")
    REFERENCES runtap.provider_oauth_grants(profile, "account", "provider") DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE runtap.oauth_account_links ADD FOREIGN KEY (profile, "app", "slot", "subject", "account")
    REFERENCES runtap.account_links(profile, "app", "slot", "subject", "account") DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE runtap.oauth_account_policies ADD FOREIGN KEY (profile, "client_id")
    REFERENCES runtap.oauth_clients(profile, "id") DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE runtap.oauth_client_app_scope ADD FOREIGN KEY (profile, "app")
    REFERENCES runtap.apps(profile, "app") DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE runtap.oauth_client_app_scope ADD FOREIGN KEY (profile, "client_id")
    REFERENCES runtap.oauth_clients(profile, "id") DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE runtap.oauth_consent_revision ADD FOREIGN KEY (profile, "account")
    REFERENCES runtap.native_oauth_accounts(profile, "account") DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE runtap.oauth_grant_sessions ADD FOREIGN KEY (profile, "client_id")
    REFERENCES runtap.oauth_clients(profile, "id") DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE runtap.oauth_grant_sessions ADD FOREIGN KEY (profile, "grant_id")
    REFERENCES runtap.agent_grants(profile, "id") DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE runtap.oauth_refresh_history ADD FOREIGN KEY (profile, "grant_id")
    REFERENCES runtap.oauth_grant_sessions(profile, "grant_id") DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE runtap.provider_account_health ADD FOREIGN KEY (profile, "account")
    REFERENCES runtap.provider_accounts(profile, "id") DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE runtap.provider_account_health ADD FOREIGN KEY (profile, "app")
    REFERENCES runtap.apps(profile, "app") DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE runtap.provider_oauth_automatic_clients ADD FOREIGN KEY (profile, "client")
    REFERENCES runtap.provider_oauth_clients(profile, "id") DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE runtap.provider_oauth_client_groups ADD FOREIGN KEY (profile, "group_id")
    REFERENCES runtap.access_groups(profile, "id") DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE runtap.provider_oauth_client_groups ADD FOREIGN KEY (profile, "client")
    REFERENCES runtap.provider_oauth_clients(profile, "id") DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE runtap.provider_oauth_client_origins ADD FOREIGN KEY (profile, "client")
    REFERENCES runtap.provider_oauth_clients(profile, "id") DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE runtap.provider_oauth_grants ADD FOREIGN KEY (profile, "account")
    REFERENCES runtap.native_oauth_accounts(profile, "account") DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE runtap.remote_connectors ADD FOREIGN KEY (profile, "app")
    REFERENCES runtap.apps(profile, "app") DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE runtap.tool_access ADD FOREIGN KEY (profile, "app")
    REFERENCES runtap.apps(profile, "app") DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE runtap.tool_access ADD FOREIGN KEY (profile, "grant_id")
    REFERENCES runtap.agent_grants(profile, "id") DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE runtap.workspace_apps ADD FOREIGN KEY (profile, "app")
    REFERENCES runtap.apps(profile, "app") DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE runtap.workspace_apps ADD FOREIGN KEY (profile, "grant_id")
    REFERENCES runtap.workspace_grants(profile, "grant_id") DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE runtap.workspace_grants ADD FOREIGN KEY (profile, "grant_id")
    REFERENCES runtap.agent_grants(profile, "id") DEFERRABLE INITIALLY DEFERRED;
