export function localProfileEnvironment(profile) {
  const environment = { ...process.env, HOME: profile };
  delete environment.RUNTAP_VAULT_KEY_FILE;
  return environment;
}
