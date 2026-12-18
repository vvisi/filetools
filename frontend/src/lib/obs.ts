import type { ObsProfile } from "@/lib/domain";

const s3Scheme = "s3://";

export function normalizeObsBucketName(value: string): string | null {
  const bucket = value.trim();
  if (bucket === "") return null;
  const validCharacters = /^[a-z0-9][a-z0-9.-]{1,61}[a-z0-9]$/u.test(bucket);
  const invalidSeparator = bucket.includes("..") || bucket.includes(".-") || bucket.includes("-.");
  if (!validCharacters || invalidSeparator || isIpv4Address(bucket)) {
    throw new Error("OBS 默认桶必须是 3 到 63 位小写字母、数字、连字符或句点组成的合法桶名称");
  }
  return bucket;
}

export function normalizeObsLocation(value: string): string {
  const trimmed = value.trim();
  if (!/^(?:s3|obs):\/\//iu.test(trimmed)) throw new Error("OBS 路径必须以 s3:// 开头");
  const canonical = trimmed.replace(/^obs:\/\//iu, s3Scheme);
  const rest = canonical.slice(s3Scheme.length);
  const [rawBucket = "", ...rawSegments] = rest.split("/");
  const bucket = normalizeObsBucketName(rawBucket);
  if (!bucket) throw new Error("OBS 桶名称无效");
  const hasTrailingSlash = rest.endsWith("/") || rawSegments.length === 0;
  const segments = rawSegments.filter(Boolean);
  // `?` and `#` are legal anywhere in an S3/OBS key, so browse entries listed
  // from the backend may carry them (2026-09-18 incident key). Backslash stays
  // rejected to mirror the backend: it is reserved as a local path separator
  // and would break download path safety.
  if (segments.some((segment) => segment === "." || segment === ".." || segment.includes("\\") || hasControlCharacter(segment))) {
    throw new Error("OBS 路径不能包含点段或反斜杠（反斜杠保留为本地路径分隔符）");
  }
  return `s3://${bucket}${segments.length === 0 ? "/" : `/${segments.join("/")}${hasTrailingSlash ? "/" : ""}`}`;
}

export function profileDefaultObsLocation(profile: Pick<ObsProfile, "default_bucket">): string | null {
  const bucket = profile.default_bucket ? normalizeObsBucketName(profile.default_bucket) : null;
  return bucket ? `s3://${bucket}/` : null;
}

export function normalizeProfileObsLocation(value: string, profile: ObsProfile): string {
  const defaultLocation = profileDefaultObsLocation(profile);
  if (!defaultLocation) throw new Error(`OBS 配置“${profile.name}”未设置默认桶`);
  const location = normalizeObsLocation(value);
  if (obsBucketName(location) !== obsBucketName(defaultLocation)) {
    throw new Error(`OBS 路径必须位于配置“${profile.name}”允许的边界 ${defaultLocation}`);
  }
  return location;
}

export function obsBucketName(location: string): string {
  return obsLocationSegments(location)[0] ?? "";
}

export function obsLocationSegments(location: string): string[] {
  return normalizeObsLocation(location).slice(s3Scheme.length).split("/").filter(Boolean);
}

function hasControlCharacter(value: string): boolean {
  return Array.from(value).some((character) => {
    const codePoint = character.codePointAt(0) ?? 0;
    return codePoint < 32 || codePoint === 127;
  });
}

function isIpv4Address(value: string): boolean {
  const parts = value.split(".");
  return parts.length === 4
    && parts.every((part) => /^\d{1,3}$/u.test(part) && Number(part) <= 255);
}
