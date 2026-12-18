export function platformSecretReference(platform: string | undefined, profileId: string): string | null {
  switch (platform) {
    case "windows": return ["windows", "dpapi-v1"].join("-") + ":" + profileId;
    case "macos": return ["macos", "keychain-v1"].join("-") + ":" + profileId;
    case "linux": return ["linux", "secret-service-v1"].join("-") + ":" + profileId;
    default: return null;
  }
}
