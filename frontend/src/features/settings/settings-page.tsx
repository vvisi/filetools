import { UpdateControls } from "./app-updates";
import { zodResolver } from "@hookform/resolvers/zod";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Cloud, History, SlidersHorizontal, ArrowUpCircle, Cpu, DatabaseZap, Download, FolderOpen, KeyRound, Pencil, Plus, RefreshCw, Save, ServerCog, Trash2, X } from "lucide-react";
import { useEffect, useMemo, useRef, useState, type FormEvent } from "react";
import { useForm } from "react-hook-form";

import { PageHeader } from "@/components/shell/page-header";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "@/components/ui/card";
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { Field, FieldError, FieldGroup, FieldLabel } from "@/components/ui/field";
import { Input, Select } from "@/components/ui/input";
import { ErrorState, LoadingState } from "@/components/ui/status-state";
import { useToast } from "@/components/ui/toast-context";
import { appSettingsSchema, MAX_COMMAND_TIMEOUT_SECONDS, type AppSettings, type AwsCliToolStatus, type ManagedCredentials, type ObsProfile } from "@/lib/domain";
import { displayWindowsPath } from "@/lib/formatters";
import { normalizeClientError } from "@/lib/errors";
import { normalizeObsBucketName } from "@/lib/obs";
import { fileToolsClient } from "@/lib/tauri-client";
import { appVersion } from "@/lib/version";
import { platformSecretReference } from "./profile-secrets";

const settingsKey = ["settings"] as const;
const profilesKey = ["obs-profiles"] as const;
type SupportedProfileKind = "managed_secret" | "aws_shared_profile";
type ProfileErrors = Partial<Record<"name" | "defaultBucket" | "path" | "endpoint" | "region" | "caBundle" | "accessKey" | "secretKey" | "securityToken", string>>;

interface ProfileDraft {
  id: string;
  mode: "create" | "edit";
  name: string;
  kind: SupportedProfileKind;
  legacySecret: boolean;
  path: string;
  endpoint: string;
  defaultBucket: string;
  region: string;
  addressingStyle: "path" | "virtual" | "auto";
  tlsVerify: boolean;
  caBundle: string;
  configPath: string;
  credentialsPath: string;
  defaultArgs: string[];
  createdAt: string;
}

interface CredentialDraft {
  accessKey: string;
  secretKey: string;
  securityToken: string;
}

const emptyCredentials: CredentialDraft = { accessKey: "", secretKey: "", securityToken: "" };

export function SettingsPage() {
  const queryClient = useQueryClient();
  const { toast } = useToast();
  const settingsQuery = useQuery({ queryKey: settingsKey, queryFn: () => fileToolsClient.getSettings() });
  const profilesQuery = useQuery({ queryKey: profilesKey, queryFn: () => fileToolsClient.listProfiles() });
  const awsCliStatusQuery = useQuery({ queryKey: ["aws-cli-status"], queryFn: () => fileToolsClient.getAwsCliStatus(), retry: false });
  const capabilitiesQuery = useQuery({
    queryKey: ["capabilities", "settings"],
    queryFn: () => fileToolsClient.getCapabilities(),
    retry: false,
  });
  const isWindows = capabilitiesQuery.data?.windowsV1 ?? false;
  const form = useForm<AppSettings>({ resolver: zodResolver(appSettingsSchema) });
  const [profileDraft, setProfileDraft] = useState<ProfileDraft | null>(null);
  const [credentialDraft, setCredentialDraft] = useState<CredentialDraft>(emptyCredentials);
  const [profileErrors, setProfileErrors] = useState<ProfileErrors>({});
  const [profileSavePending, setProfileSavePending] = useState(false);
  const [profileSaveError, setProfileSaveError] = useState<string | null>(null);
  const [awsSharedProfiles, setAwsSharedProfiles] = useState<string[]>([]);
  const [awsSharedProfilesError, setAwsSharedProfilesError] = useState<string | null>(null);
  const [awsSharedProfilesPending, setAwsSharedProfilesPending] = useState(false);
  const [deleteTarget, setDeleteTarget] = useState<ObsProfile | null>(null);
  const [deleteError, setDeleteError] = useState<string | null>(null);

  async function selectSettingsFile(target: "awsCli" | "awsConfig" | "awsCredentials" | "caBundle" | "externalConfig") {
    try {
      const path = await fileToolsClient.selectLocalPath("file");
      if (!path) return;
      if (target === "awsCli") {
        form.setValue("aws_cli_path", path, { shouldDirty: true, shouldValidate: true });
        form.setValue("aws_cli_source", "custom", { shouldDirty: true, shouldValidate: true });
      } else if (target === "awsConfig") {
        updateProfileDraft({ configPath: path });
      } else if (target === "awsCredentials") {
        updateProfileDraft({ credentialsPath: path });
      } else if (target === "caBundle") {
        updateProfileDraft({ caBundle: path });
      } else {
        updateProfileDraft({ path });
        setProfileErrors((current) => {
          const next = { ...current };
          delete next.path;
          return next;
        });
      }
    } catch (error) {
      toast({ tone: "error", title: "选择文件失败", description: normalizeClientError(error).message });
    }
  }

  useEffect(() => {
    if (settingsQuery.data) form.reset(settingsQuery.data);
  }, [form, settingsQuery.data]);

  const cpuThreads = useMemo(() => {
    const reportedThreads = navigator.hardwareConcurrency;
    return Number.isInteger(reportedThreads) && reportedThreads > 0 ? reportedThreads : null;
  }, []);

  const saveMutation = useMutation({
    mutationFn: (settings: AppSettings) => fileToolsClient.saveSettings(settings),
    onSuccess: (settings) => {
      queryClient.setQueryData(settingsKey, settings);
      void queryClient.invalidateQueries({ queryKey: ["aws-cli-status"] });
      form.reset(settings);
      toast({ tone: "success", title: "设置已保存" });
    },
    onError: (error) => toast({ tone: "error", title: "保存失败", description: normalizeClientError(error).message }),
  });

  const retentionMutation = useMutation({
    mutationFn: () => fileToolsClient.applyRetention(),
    onSuccess: (result) => toast({ tone: "success", title: "历史维护完成", description: `删除任务 ${result.deleted_tasks} 个，事件 ${result.deleted_events} 条。` }),
    onError: (error) => toast({ tone: "error", title: "历史维护失败", description: normalizeClientError(error).message }),
  });

  const deleteMutation = useMutation({
    mutationFn: (profileId: string) => fileToolsClient.deleteProfile(profileId),
    onSuccess: async () => {
      const deletedId = deleteTarget?.id;
      setDeleteTarget(null);
      setDeleteError(null);
      if (profileDraft?.id === deletedId) closeProfileEditor();
      const [settings] = await Promise.all([
        fileToolsClient.getSettings(),
        queryClient.invalidateQueries({ queryKey: profilesKey }),
      ]);
      queryClient.setQueryData(settingsKey, settings);
      form.reset(settings);
      toast({ tone: "success", title: "OBS 配置档已删除" });
    },
    onError: (error) => setDeleteError(normalizeClientError(error).message),
  });

  const awsCliStatus = awsCliStatusQuery.data;
  const ensureAwsCliMutation = useMutation({
    mutationFn: () => fileToolsClient.ensureAwsCliReady(),
    onSuccess: (status) => {
      queryClient.setQueryData(["aws-cli-status"], status);
      toast({ tone: "success", title: "AWS CLI 已就绪" });
    },
    onError: (error) => toast({ tone: "error", title: "AWS CLI 安装失败", description: normalizeClientError(error).message }),
  });

  const profileValidationMutation = useMutation({
    mutationFn: (profileId: string) => fileToolsClient.validateObsProfileReadonly(profileId),
    onSuccess: (result) => toast({ tone: "success", title: "配置验证通过", description: `默认桶 ${result.defaultBucket} 可只读访问。` }),
    onError: (error) => toast({ tone: "error", title: "配置验证失败", description: normalizeClientError(error).message }),
  });

  function openNewProfile() {
    setProfileDraft({
      id: crypto.randomUUID(),
      mode: "create",
      name: "",
      kind: "aws_shared_profile",
      legacySecret: false,
      path: "",
      endpoint: "",
      defaultBucket: "",
      region: "us-east-1",
      addressingStyle: "path",
      tlsVerify: true,
      caBundle: "",
      configPath: "",
      credentialsPath: "",
      defaultArgs: [],
      createdAt: new Date().toISOString(),
    });
    setCredentialDraft(emptyCredentials);
    setProfileErrors({});
    setProfileSaveError(null);
  }

  function openExistingProfile(profile: ObsProfile) {
    if (profile.kind.kind === "environment" || profile.kind.kind === "external_config") {
      toast({ tone: "error", title: "当前版本不支持此配置档类型" });
      return;
    }
    setProfileDraft({
      id: profile.id,
      mode: "edit",
      name: profile.name,
      kind: profile.kind.kind === "aws_shared_profile" ? "aws_shared_profile" : "managed_secret",
      legacySecret: profile.kind.kind === "managed_windows_secret",
      path: profile.aws?.shared_profile?.name ?? "",
      endpoint: profile.endpoint ?? "",
      defaultBucket: profile.default_bucket ?? "",
      region: profile.aws?.region ?? "us-east-1",
      addressingStyle: profile.aws?.addressing_style ?? "path",
      tlsVerify: profile.aws?.tls.verify ?? true,
      caBundle: profile.aws?.tls.ca_bundle ?? "",
      configPath: profile.aws?.shared_profile?.config_path ?? "",
      credentialsPath: profile.aws?.shared_profile?.credentials_path ?? "",
      defaultArgs: profile.legacy_default_args ?? profile.default_args ?? [],
      createdAt: profile.created_at,
    });
    setCredentialDraft(emptyCredentials);
    setProfileErrors({});
    setProfileSaveError(null);
  }

  function closeProfileEditor() {
    setProfileDraft(null);
    setCredentialDraft(emptyCredentials);
    setProfileErrors({});
    setProfileSaveError(null);
    setAwsSharedProfiles([]);
    setAwsSharedProfilesError(null);
  }

  async function loadAwsSharedProfiles() {
    if (!profileDraft || profileDraft.kind !== "aws_shared_profile") return;
    setAwsSharedProfilesPending(true);
    setAwsSharedProfilesError(null);
    try {
      const names = await fileToolsClient.listAwsSharedProfiles(
        profileDraft.configPath.trim() || null,
        profileDraft.credentialsPath.trim() || null,
      );
      setAwsSharedProfiles(names);
    } catch (error) {
      setAwsSharedProfilesError(normalizeClientError(error).message);
    } finally {
      setAwsSharedProfilesPending(false);
    }
  }

  function updateProfileDraft(patch: Partial<ProfileDraft>) {
    setProfileDraft((current) => {
      if (!current) return current;
      const next = { ...current, ...patch };
      // HTTP endpoints are explicitly plaintext.  Keep the draft aligned with
      // the core contract so a user switching from HTTPS cannot accidentally
      // carry TLS-only options into an HTTP profile.
      if (next.endpoint.trim().toLowerCase().startsWith("http://")) {
        next.tlsVerify = true;
        next.caBundle = "";
      }
      return next;
    });
    setProfileErrors({});
    setProfileSaveError(null);
  }

  function updateCredentialDraft(patch: Partial<CredentialDraft>) {
    setCredentialDraft((current) => ({ ...current, ...patch }));
    setProfileErrors({});
    setProfileSaveError(null);
  }

  async function saveProfile(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (!profileDraft) return;

    const validationErrors = validateProfileDraft(profileDraft, credentialDraft);
    if (Object.keys(validationErrors).length > 0) {
      setProfileErrors(validationErrors);
      return;
    }

    const secretRef = profileDraft.kind === "managed_secret"
      ? platformSecretReference(capabilitiesQuery.data?.platform, profileDraft.id)
      : null;
    if (profileDraft.kind === "managed_secret" && !secretRef) {
      setProfileSaveError("无法识别当前系统的安全存储。请刷新状态后重试。");
      return;
    }

    const profile: ObsProfile = {
      id: profileDraft.id,
      name: profileDraft.name.trim(),
      kind: profileDraft.kind === "aws_shared_profile"
        ? { kind: "aws_shared_profile" }
        : { kind: "managed_secret", secret_ref: secretRef! },
      endpoint: profileDraft.endpoint.trim(),
      aws: {
        region: profileDraft.region.trim(),
        addressing_style: profileDraft.addressingStyle,
        tls: { verify: profileDraft.tlsVerify, ca_bundle: profileDraft.caBundle.trim() || null },
        shared_profile: profileDraft.kind === "aws_shared_profile" ? {
          name: profileDraft.path.trim(),
          config_path: profileDraft.configPath.trim() || null,
          credentials_path: profileDraft.credentialsPath.trim() || null,
        } : null,
        migration_state: "ready",
      },
      default_bucket: normalizeObsBucketName(profileDraft.defaultBucket),
      legacy_default_args: profileDraft.defaultArgs,
      created_at: profileDraft.createdAt,
    };
    const credentials: ManagedCredentials | null = profileDraft.kind === "managed_secret"
      ? {
          access_key: credentialDraft.accessKey,
          secret_key: credentialDraft.secretKey,
          security_token: credentialDraft.securityToken === "" ? null : credentialDraft.securityToken,
        }
      : null;

    setProfileSavePending(true);
    setProfileSaveError(null);
    try {
      await fileToolsClient.saveProfile(profile, credentials);
      setCredentialDraft(emptyCredentials);
      await queryClient.invalidateQueries({ queryKey: profilesKey });
      closeProfileEditor();
      toast({ tone: "success", title: "OBS 配置档已保存" });
    } catch (error) {
      setProfileSaveError(normalizeClientError(error).message);
    } finally {
      setProfileSavePending(false);
    }
  }

  const page = useRef<HTMLDivElement>(null);
  const [currentGroup, setCurrentGroup] = useState("profiles");
  useEffect(() => {
    const container = page.current;
    const stage = container?.closest(".stage");
    if (!container || !stage) return;
    const sections = [...container.querySelectorAll<HTMLElement>(".settings-sections [id^='settings-'][data-slot=card]")];
    function trackGroup() {
      if (!stage || !container || !container.clientHeight) return;
      const threshold = stage.getBoundingClientRect().top + 96;
      const last = stage.scrollHeight - stage.scrollTop - stage.clientHeight < 2;
      const section = last ? sections.at(-1) : sections.filter(item => item.getBoundingClientRect().top <= threshold).at(-1);
      container.dataset.scrolled = String(stage.scrollTop > 26);
      setCurrentGroup(section?.id.slice("settings-".length) ?? "profiles");
    }
    trackGroup();
    stage.addEventListener("scroll", trackGroup, { passive: true });
    return () => stage.removeEventListener("scroll", trackGroup);
  }, [settingsQuery.isSuccess]);

  if (settingsQuery.isPending) return <LoadingState label="正在加载设置" />;
  if (settingsQuery.isError) {
    return <ErrorState
      description={normalizeClientError(settingsQuery.error).message}
      action={<Button type="button" onClick={() => void settingsQuery.refetch()}>重试</Button>}
    />;
  }

  return <div ref={page} className="settings-page">
    <PageHeader
      title="设置"
      actions={<Button type="submit" form="settings-form" variant="primary" size="lg" disabled={saveMutation.isPending}>
        <Save className="size-4" aria-hidden="true" />
        {saveMutation.isPending ? "正在保存" : "保存设置"}
      </Button>}
    />

    <nav className="settings-index" aria-label="设置分组">
      {[
        { id: "profiles", name: "云端账户", icon: Cloud },
        { id: "runtime", name: "当前连接", icon: ServerCog },
        { id: "transfer", name: "传输参数", icon: SlidersHorizontal },
        { id: "retention", name: "历史与日志", icon: History },
        { id: "tool", name: "传输工具", icon: Download },
        { id: "status", name: "运行环境", icon: Cpu },
        { id: "about", name: "软件更新", icon: ArrowUpCircle },
      ].map(({ id, name, icon: Icon }) => <button key={id} type="button" aria-current={currentGroup === id ? "location" : undefined} onClick={() => {
        const section = document.getElementById("settings-" + id);
        section?.scrollIntoView({ block: "start" });
        section?.focus({ preventScroll: true });
      }}><Icon aria-hidden="true" />{name}</button>)}
    </nav>
    <div className="settings-sections">
    <Card id="settings-profiles" tabIndex={-1}>
      <CardHeader>
        <CardTitle>OBS 配置档</CardTitle>
        <Button type="button" onClick={openNewProfile} disabled={profileSavePending}>
          <Plus className="size-4" aria-hidden="true" />新建配置档
        </Button>
      </CardHeader>
      <CardContent className="flex flex-col gap-5">
        {profilesQuery.isPending ? <LoadingState label="正在加载 OBS 配置档" /> : null}
        {profilesQuery.isError ? <ErrorState
          title="配置档加载失败"
          description={normalizeClientError(profilesQuery.error).message}
          action={<Button type="button" onClick={() => void profilesQuery.refetch()}>重试</Button>}
        /> : null}
        {profilesQuery.isSuccess && profilesQuery.data.length === 0 ? <p className="rounded-lg border border-dashed border-[var(--ft-border)] px-4 py-8 text-center text-sm text-[var(--ft-muted)]">尚未创建 OBS 配置档。</p> : null}
        {profilesQuery.isSuccess && profilesQuery.data.length > 0 ? <div className="divide-y divide-[var(--ft-border)] rounded-lg border border-[var(--ft-border)]">
          {profilesQuery.data.map((profile) => {
            const isEnvironment = profile.kind.kind === "environment";
            const isActive = form.watch("active_obs_profile_id") === profile.id;
            return <div key={profile.id} role="group" aria-label={`${profile.name} 配置档`} className="flex items-start gap-4 px-4 py-3">
              <KeyRound className="mt-1 size-4 shrink-0 text-[var(--ft-muted)]" aria-hidden="true" />
              <div className="min-w-0 flex-1">
                <div className="flex flex-wrap items-center gap-2">
                  <p className="font-semibold">{profile.name}</p>
                  <Badge tone={isEnvironment ? "warning" : profile.kind.kind === "managed_windows_secret" || profile.kind.kind === "managed_secret" ? "info" : "neutral"}>{profileKindLabel(profile)}</Badge>
                  {isActive ? <Badge tone="success">当前使用</Badge> : null}
                </div>
                <p className="mt-1 truncate text-sm text-[var(--ft-muted)]">{profileLocation(profile)}</p>
                <p className="mt-1 truncate text-xs text-[var(--ft-muted)]">默认桶：{profile.default_bucket ?? "未配置"}</p>
              </div>
              {!isEnvironment ? <div className="flex shrink-0 items-center gap-2">
                <Button type="button" size="sm" onClick={() => profileValidationMutation.mutate(profile.id)} disabled={profileValidationMutation.isPending}><RefreshCw className="size-3.5" aria-hidden="true" />验证</Button>
                <Button type="button" size="sm" onClick={() => openExistingProfile(profile)} disabled={profileSavePending}><Pencil className="size-3.5" aria-hidden="true" />编辑</Button>
                <Button type="button" size="sm" variant="danger" onClick={() => { setDeleteError(null); setDeleteTarget(profile); }} disabled={deleteMutation.isPending}><Trash2 className="size-3.5" aria-hidden="true" />删除</Button>
              </div> : <Badge tone="neutral">只读</Badge>}
            </div>;
          })}
        </div> : null}

        {profileDraft ? <form aria-label={profileDraft.mode === "create" ? "新建 OBS 配置档" : "编辑 OBS 配置档"} onSubmit={(event) => void saveProfile(event)} className="rounded-lg border border-[var(--ft-border)] bg-[var(--ft-surface-muted)] p-4">
          <div className="mb-4 flex items-start justify-between gap-4">
            <div>
              <h3 className="font-semibold">{profileDraft.mode === "create" ? "新建配置档" : `编辑：${profileDraft.name}`}</h3>
              <p className="mt-1 text-sm text-[var(--ft-muted)]">系统安全存储会使用当前系统的凭据保管库。SQLite 只保存认证加密后的凭据，不会将密钥放入任务、通知或导出。</p>
            </div>
            <Button type="button" size="icon" variant="ghost" onClick={closeProfileEditor} disabled={profileSavePending} aria-label="关闭配置档编辑器"><X className="size-4" aria-hidden="true" /></Button>
          </div>
          <FieldGroup className="grid-cols-2">
            <Field>
              <FieldLabel htmlFor="profileName">配置档名称</FieldLabel>
              <Input id="profileName" value={profileDraft.name} maxLength={128} onChange={(event) => updateProfileDraft({ name: event.target.value })} />
              {profileErrors.name ? <FieldError>{profileErrors.name}</FieldError> : null}
            </Field>
            <Field>
              <FieldLabel htmlFor="profileKind">配置档类型</FieldLabel>
              <Select id="profileKind" value={profileDraft.kind} disabled={profileDraft.mode === "edit"} onChange={(event) => {
                updateProfileDraft({ kind: event.target.value as SupportedProfileKind, path: "", endpoint: "" });
                setCredentialDraft(emptyCredentials);
              }}>
                <option value="managed_secret">系统安全存储</option>
                <option value="aws_shared_profile">AWS shared profile</option>
              </Select>
            </Field>
            {profileDraft.legacySecret ? <p className="col-span-2 text-sm text-[var(--ft-warning)]">此旧配置档使用 Windows DPAPI。保存并重新输入凭据后，FileTools 会用当前系统的安全存储替换该档案中的加密凭据。取消或关闭不会改写旧记录。</p> : null}

            <Field className="col-span-2">
              <FieldLabel htmlFor="defaultBucket">默认 OBS 桶</FieldLabel>
              <Input id="defaultBucket" value={profileDraft.defaultBucket} placeholder="example-bucket" onChange={(event) => updateProfileDraft({ defaultBucket: event.target.value })} />
              {profileErrors.defaultBucket ? <FieldError>{profileErrors.defaultBucket}</FieldError> : null}
            </Field>

            <Field>
              <FieldLabel htmlFor="awsRegion">AWS Region</FieldLabel>
              <Input id="awsRegion" value={profileDraft.region} placeholder="us-east-1" onChange={(event) => updateProfileDraft({ region: event.target.value })} />
              {profileErrors.region ? <FieldError>{profileErrors.region}</FieldError> : null}
            </Field>
            <Field>
              <FieldLabel htmlFor="addressingStyle">S3 addressing style</FieldLabel>
              <Select id="addressingStyle" value={profileDraft.addressingStyle} onChange={(event) => updateProfileDraft({ addressingStyle: event.target.value as ProfileDraft["addressingStyle"] })}>
                <option value="path">Path style（自部署 OBS 推荐）</option>
                <option value="virtual">Virtual host</option>
                <option value="auto">Auto</option>
              </Select>
            </Field>

            {profileDraft.kind === "aws_shared_profile" ? <>
              <Field className="col-span-2">
                <FieldLabel htmlFor="sharedProfileName">AWS profile 名称</FieldLabel>
                <div className="flex gap-2">
                  <Input id="sharedProfileName" list="aws-shared-profile-names" value={profileDraft.path} placeholder="obs" onChange={(event) => updateProfileDraft({ path: event.target.value })} />
                  <Button type="button" onClick={() => void loadAwsSharedProfiles()} disabled={awsSharedProfilesPending}>{awsSharedProfilesPending ? "读取中" : "读取本机 profiles"}</Button>
                </div>
                <datalist id="aws-shared-profile-names">{awsSharedProfiles.map((name) => <option key={name} value={name} />)}</datalist>
                {profileErrors.path ? <FieldError>{profileErrors.path}</FieldError> : null}
                {awsSharedProfilesError ? <FieldError>{awsSharedProfilesError}</FieldError> : null}
              </Field>
              <Field className="col-span-2">
                <FieldLabel htmlFor="sharedEndpoint">OBS Endpoint</FieldLabel>
                <Input id="sharedEndpoint" value={profileDraft.endpoint} placeholder="https://obs.example.com" onChange={(event) => updateProfileDraft({ endpoint: event.target.value })} />
                {profileErrors.endpoint ? <FieldError>{profileErrors.endpoint}</FieldError> : null}
              </Field>
              <Field className="col-span-2">
                <FieldLabel htmlFor="sharedConfigPath">AWS config 文件（可选）</FieldLabel>
                <div className="flex gap-2"><Input id="sharedConfigPath" value={profileDraft.configPath} placeholder={isWindows ? "默认 %UserProfile%\\.aws\\config" : "默认 ~/.aws/config"} onChange={(event) => updateProfileDraft({ configPath: event.target.value })} /><Button type="button" onClick={() => void selectSettingsFile("awsConfig")}><FolderOpen className="size-4" aria-hidden="true" />选择文件</Button></div>
              </Field>
              <Field className="col-span-2">
                <FieldLabel htmlFor="sharedCredentialsPath">AWS credentials 文件（可选）</FieldLabel>
                <div className="flex gap-2"><Input id="sharedCredentialsPath" value={profileDraft.credentialsPath} placeholder={isWindows ? "默认 %UserProfile%\\.aws\\credentials" : "默认 ~/.aws/credentials"} onChange={(event) => updateProfileDraft({ credentialsPath: event.target.value })} /><Button type="button" onClick={() => void selectSettingsFile("awsCredentials")}><FolderOpen className="size-4" aria-hidden="true" />选择文件</Button></div>
              </Field>
            </> : <>
              <Field className="col-span-2">
                <FieldLabel htmlFor="managedEndpoint">OBS Endpoint</FieldLabel>
                <Input id="managedEndpoint" value={profileDraft.endpoint} placeholder="https://obs.example.com" onChange={(event) => updateProfileDraft({ endpoint: event.target.value })} />
                {profileErrors.endpoint ? <FieldError>{profileErrors.endpoint}</FieldError> : null}
              </Field>
              <Field>
                <FieldLabel htmlFor="managedAccessKey">Access Key（仅本次保存）</FieldLabel>
                <Input id="managedAccessKey" type="password" autoComplete="off" value={credentialDraft.accessKey} onChange={(event) => updateCredentialDraft({ accessKey: event.target.value })} />
                {profileErrors.accessKey ? <FieldError>{profileErrors.accessKey}</FieldError> : null}
              </Field>
              <Field>
                <FieldLabel htmlFor="managedSecretKey">Secret Key（仅本次保存）</FieldLabel>
                <Input id="managedSecretKey" type="password" autoComplete="off" value={credentialDraft.secretKey} onChange={(event) => updateCredentialDraft({ secretKey: event.target.value })} />
                {profileErrors.secretKey ? <FieldError>{profileErrors.secretKey}</FieldError> : null}
              </Field>
              <Field className="col-span-2">
                <FieldLabel htmlFor="managedSecurityToken">Security Token（可选，仅本次保存）</FieldLabel>
                <Input id="managedSecurityToken" type="password" autoComplete="off" value={credentialDraft.securityToken} onChange={(event) => updateCredentialDraft({ securityToken: event.target.value })} />
                {profileErrors.securityToken ? <FieldError>{profileErrors.securityToken}</FieldError> : null}
              </Field>
            </>}
            <Field className="col-span-2">
              {/** TLS controls are intentionally unavailable for explicit HTTP. */}
              <label className="flex items-center gap-2 text-sm font-medium" htmlFor="tlsVerify">
                <Input id="tlsVerify" type="checkbox" className="size-4" checked={profileDraft.tlsVerify} disabled={profileDraft.endpoint.trim().toLowerCase().startsWith("http://")} onChange={(event) => updateProfileDraft({ tlsVerify: event.target.checked })} />
                验证 HTTPS 证书（推荐）
              </label>
              {!profileDraft.endpoint.trim().toLowerCase().startsWith("http://") && !profileDraft.tlsVerify ? <p className="text-xs text-amber-700">已显式关闭证书校验，仅用于受控内网测试。</p> : null}
            </Field>
            <Field className="col-span-2">
              <FieldLabel htmlFor="caBundle">内部 CA bundle（可选）</FieldLabel>
              <div className="flex gap-2"><Input id="caBundle" value={profileDraft.caBundle} placeholder={isWindows ? "例如 D:\\certs\\obs-ca.pem" : "例如 /etc/ssl/certs/obs-ca.pem"} disabled={!profileDraft.tlsVerify || profileDraft.endpoint.trim().toLowerCase().startsWith("http://")} onChange={(event) => updateProfileDraft({ caBundle: event.target.value })} /><Button type="button" onClick={() => void selectSettingsFile("caBundle")} disabled={!profileDraft.tlsVerify || profileDraft.endpoint.trim().toLowerCase().startsWith("http://")}><FolderOpen className="size-4" aria-hidden="true" />选择文件</Button></div>
              {profileErrors.caBundle ? <FieldError>{profileErrors.caBundle}</FieldError> : null}
            </Field>
          </FieldGroup>
          {profileDraft.endpoint.trim().toLowerCase().startsWith("http://") ? <p className="mt-3 rounded-md border border-amber-300 bg-amber-50 px-3 py-2 text-sm text-amber-800">当前 Endpoint 使用 HTTP 明文传输，不会自动降级或附加 TLS 选项。</p> : null}
          {profileSaveError ? <FieldError className="mt-4">{profileSaveError}</FieldError> : null}
          <div className="mt-4 flex justify-end gap-2">
            <Button type="button" onClick={closeProfileEditor} disabled={profileSavePending}>取消</Button>
            <Button type="submit" variant="primary" disabled={profileSavePending}><Save className="size-4" aria-hidden="true" />{profileSavePending ? "正在保存配置档" : "保存配置档"}</Button>
          </div>
        </form> : null}
      </CardContent>
    </Card>

    <form id="settings-form" onSubmit={form.handleSubmit((settings) => saveMutation.mutate(settings))} className="flex flex-col gap-6">
      <Card id="settings-runtime" tabIndex={-1}>
        <CardHeader>
          <div>
            <CardTitle>OBS 运行配置</CardTitle>
          </div>
        </CardHeader>
        <CardContent>
          <FieldGroup className="grid-cols-2">
            <Field>
              <FieldLabel htmlFor="activeObsProfile">活动 OBS 配置</FieldLabel>
              <Select
                id="activeObsProfile"
                disabled={profilesQuery.isPending || profilesQuery.isError}
                {...form.register("active_obs_profile_id", { setValueAs: (value) => value === "" ? null : value })}
              >
                <option value="">不使用 OBS 配置</option>
                {profilesQuery.data?.map((profile) => <option key={profile.id} value={profile.id}>{profile.name}</option>)}
              </Select>
              {form.formState.errors.active_obs_profile_id ? <FieldError>{form.formState.errors.active_obs_profile_id.message}</FieldError> : null}
            </Field>
            <Field>
              <FieldLabel htmlFor="awsCliSource">AWS CLI 来源</FieldLabel>
              <Select id="awsCliSource" {...form.register("aws_cli_source", { onChange: (event) => {
                const source = event.target.value as AppSettings["aws_cli_source"];
                if (source !== "custom") form.setValue("aws_cli_path", null, { shouldDirty: true });
              } })}>
                <option value="managed_installer">{isWindows ? "FileTools 内置 MSI" : "自动发现系统 AWS CLI"}</option>
                <option value="custom">用户指定路径</option>
                <option value="automatic">环境变量 / PATH 自动发现</option>
              </Select>
            </Field>
            <Field>
              <FieldLabel htmlFor="awsCliPath">AWS CLI 路径</FieldLabel>
              <div className="flex gap-2"><Input id="awsCliPath" disabled={form.watch("aws_cli_source") !== "custom"} placeholder={form.watch("aws_cli_source") === "custom" ? (isWindows ? "D:\\Program Files\\Amazon\\AWSCLIV2\\aws.exe" : "/opt/homebrew/bin/aws") : "由来源模式决定"} {...form.register("aws_cli_path", { setValueAs: (value) => value === "" ? null : value })} /><Button type="button" onClick={() => void selectSettingsFile("awsCli")} disabled={form.watch("aws_cli_source") !== "custom"}><FolderOpen className="size-4" aria-hidden="true" />选择文件</Button></div>
              {form.formState.errors.aws_cli_path ? <FieldError>{form.formState.errors.aws_cli_path.message}</FieldError> : null}
            </Field>
          </FieldGroup>
        </CardContent>
      </Card>

      <Card id="settings-transfer" tabIndex={-1}>
        <CardHeader><CardTitle>传输设置</CardTitle></CardHeader>
        <CardContent>
          <FieldGroup className="grid-cols-2">
            <Field>
              <FieldLabel htmlFor="timeout">命令超时（秒）</FieldLabel>
              <Input id="timeout" type="number" min={1} max={MAX_COMMAND_TIMEOUT_SECONDS} className="min-w-28" aria-describedby="timeout-description" {...form.register("command_timeout_seconds", { valueAsNumber: true })} />
              <p id="timeout-description" className="text-xs text-[var(--ft-muted)]">默认 7 天（{MAX_COMMAND_TIMEOUT_SECONDS} 秒）。同步时，每次收到新进度都会重新计时。</p>
              {form.formState.errors.command_timeout_seconds ? <FieldError>{form.formState.errors.command_timeout_seconds.message}</FieldError> : null}
            </Field>
            <Field><FieldLabel htmlFor="retries">OBS 资源操作自动重试次数</FieldLabel><Input id="retries" type="number" min={0} max={5} className="min-w-28" aria-describedby="retries-description" {...form.register("max_retries", { valueAsNumber: true })} /><p id="retries-description" className="text-xs text-[var(--ft-muted)]">0 表示关闭自动重试；1-5 表示首次执行后的额外尝试次数，适用于 OBS 复制、移动、删除、下载和同步。</p>{form.formState.errors.max_retries ? <FieldError>{form.formState.errors.max_retries.message}</FieldError> : null}</Field>
          </FieldGroup>
        </CardContent>
      </Card>

      <Card id="settings-retention" tabIndex={-1}>
        <CardHeader><CardTitle>历史保留</CardTitle><Button type="button" onClick={() => retentionMutation.mutate()} disabled={retentionMutation.isPending}><DatabaseZap className="size-4" aria-hidden="true" />{retentionMutation.isPending ? "正在维护" : "立即维护"}</Button></CardHeader>
        <CardContent>
          <FieldGroup className="grid-cols-3">
            <Field><FieldLabel htmlFor="successDays">成功任务（天）</FieldLabel><Input id="successDays" type="number" min={1} max={3650} className="min-w-28" {...form.register("successful_task_retention_days", { valueAsNumber: true })} />{form.formState.errors.successful_task_retention_days ? <FieldError>{form.formState.errors.successful_task_retention_days.message}</FieldError> : null}</Field>
            <Field><FieldLabel htmlFor="failedDays">失败任务（天）</FieldLabel><Input id="failedDays" type="number" min={1} max={3650} className="min-w-28" {...form.register("failed_task_retention_days", { valueAsNumber: true })} />{form.formState.errors.failed_task_retention_days ? <FieldError>{form.formState.errors.failed_task_retention_days.message}</FieldError> : null}</Field>
            <Field><FieldLabel htmlFor="logDays">活动日志（天）</FieldLabel><Input id="logDays" type="number" min={1} max={3650} className="min-w-28" {...form.register("log_retention_days", { valueAsNumber: true })} />{form.formState.errors.log_retention_days ? <FieldError>{form.formState.errors.log_retention_days.message}</FieldError> : null}</Field>
          </FieldGroup>
        </CardContent>
      </Card>
    </form>

    <Card id="settings-tool" tabIndex={-1}>
      <CardHeader>
        <div>
          <CardTitle>AWS CLI 工具</CardTitle>
          <CardDescription>{isWindows ? "云端传输使用 AWS CLI v2。缺少工具时可从内置安装包安装。" : "云端传输使用系统 AWS CLI v2。请先安装 AWS CLI，或设置可执行文件路径。"}</CardDescription>
        </div>
        <Badge tone={awsCliStatus?.ready ? "success" : awsCliStatus ? "warning" : "neutral"}>
          {awsCliStatus ? (awsCliStatus.ready ? "已就绪" : "不可用") : "正在读取工具状态"}
        </Badge>
      </CardHeader>
      <CardContent className="flex flex-col gap-4">
        {awsCliStatusQuery.isPending ? <LoadingState label="正在验证 AWS CLI" /> : null}
        {awsCliStatusQuery.isError ? <ErrorState title="AWS CLI 状态不可用" description={normalizeClientError(awsCliStatusQuery.error).message} action={<Button type="button" onClick={() => void awsCliStatusQuery.refetch()}>重试</Button>} /> : null}
        {awsCliStatus ? <><dl className="grid gap-3 text-sm md:grid-cols-2">
          <div><dt className="text-[var(--ft-muted)]">来源</dt><dd className="mt-1 font-medium">{awsCliSourceLabel(awsCliStatus, isWindows)}</dd></div>
          <div><dt className="text-[var(--ft-muted)]">版本</dt><dd className="mt-1 font-medium">{awsCliStatus.version ?? "—"}</dd></div>
          <div className="md:col-span-2"><dt className="text-[var(--ft-muted)]">实际路径</dt><dd className="mt-1 break-all font-mono text-xs">{awsCliStatus.executablePath ? displayWindowsPath(awsCliStatus.executablePath) : "—"}</dd></div>
          {isWindows ? <div><dt className="text-[var(--ft-muted)]">内置 MSI 版本</dt><dd className="mt-1">{awsCliStatus.installerVersion}</dd></div> : null}
          <div><dt className="text-[var(--ft-muted)]">状态</dt><dd className="mt-1">{awsCliStatus.message}</dd></div>
        </dl>
        <div className="flex flex-wrap gap-2">
          <Button type="button" onClick={() => void awsCliStatusQuery.refetch()} disabled={awsCliStatusQuery.isFetching}><RefreshCw className="size-4" aria-hidden="true" />读取状态</Button>
          {isWindows && !awsCliStatus.ready && awsCliStatus.sourceMode !== "custom" ? <Button type="button" variant="primary" onClick={() => ensureAwsCliMutation.mutate()} disabled={ensureAwsCliMutation.isPending}><Download className="size-4" aria-hidden="true" />自动安装</Button> : null}
        </div></> : null}
      </CardContent>
    </Card>

    <Card id="settings-status" tabIndex={-1}>
      <CardHeader>
        <CardTitle>运行环境</CardTitle>
      </CardHeader>
      <CardContent className="grid gap-4 lg:grid-cols-2">
        <div className="flex items-start gap-3 rounded-lg border border-[var(--ft-border)] bg-[var(--ft-surface-muted)] p-4">
          <Cpu className="mt-0.5 size-5 shrink-0 text-[var(--ft-accent)]" aria-hidden="true" />
          <div>
            <p className="text-sm font-semibold">自动并发</p>
            <p className="mt-1 text-sm leading-6 text-[var(--ft-muted)]">
              {cpuThreads
                ? `已识别 ${cpuThreads} 个逻辑线程，传输时自动调整并发上限。`
                : "任务会根据可用线程数自动调整并发上限。"}
            </p>
          </div>
        </div>
        <div className="flex items-start gap-3 rounded-lg border border-[var(--ft-border)] bg-[var(--ft-surface-muted)] p-4">
          <ServerCog className="mt-0.5 size-5 shrink-0 text-[var(--ft-accent)]" aria-hidden="true" />
          <div>
            <p className="text-sm font-semibold">云端传输</p>
            <p className="mt-1 text-sm leading-6 text-[var(--ft-muted)]">
              {capabilitiesQuery.isPending
                ? "正在检查是否支持云端传输。"
                : capabilitiesQuery.data?.supportsObs
                  ? "支持云端传输。开始前将检查连接和路径。"
                  : capabilitiesQuery.isError
                    ? "暂时无法读取状态，开始任务时将重新检查。"
                    : "暂不支持云端传输，仍可使用本地功能。"}
            </p>
          </div>
        </div>
      </CardContent>
    </Card>

    <Card id="settings-about" tabIndex={-1}>
      <CardHeader className="items-center">
        <div className="flex items-center gap-4">
          <img src="/filetools.svg" className="size-12" alt="" draggable={false} />
          <div>
            <CardTitle>软件更新</CardTitle>
            <CardDescription>FileTools</CardDescription>
          </div>
        </div>
        <Badge tone="info">v{appVersion}</Badge>
      </CardHeader>
      <CardContent>
        <UpdateControls windows={isWindows} />
      </CardContent>
    </Card>

    </div>
    <Dialog open={deleteTarget !== null} onOpenChange={(open) => { if (!open && !deleteMutation.isPending) { setDeleteTarget(null); setDeleteError(null); } }}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>删除 OBS 配置档</DialogTitle>
          <DialogDescription>确定删除“{deleteTarget?.name}”吗？托管配置档关联的加密凭据也会一并删除，此操作无法撤销。</DialogDescription>
        </DialogHeader>
        {deleteError ? <FieldError>{deleteError}</FieldError> : null}
        <DialogFooter>
          <Button type="button" autoFocus onClick={() => { setDeleteTarget(null); setDeleteError(null); }} disabled={deleteMutation.isPending}>取消</Button>
          <Button type="button" variant="danger" onClick={() => { if (deleteTarget) deleteMutation.mutate(deleteTarget.id); }} disabled={deleteMutation.isPending}>
            <Trash2 className="size-4" aria-hidden="true" />{deleteMutation.isPending ? "正在删除" : "确认删除"}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>

  </div>;
}

function awsCliSourceLabel(status: AwsCliToolStatus, isWindows: boolean): string {
  switch (status.resolvedSource) {
    case "managed_installer": return "FileTools 内置 MSI";
    case "custom": return "用户指定路径";
    case "environment": return "FILETOOLS_AWS_CLI";
    case "current_user": return "当前用户安装";
    case "all_users": return "系统安装";
    case "path": return "PATH 自动发现";
    default: return status.sourceMode === "managed_installer" ? isWindows ? "FileTools 内置 MSI" : "系统 AWS CLI" : status.sourceMode === "custom" ? "用户指定路径" : "自动发现";
  }
}

function validateProfileDraft(profile: ProfileDraft, credentials: CredentialDraft): ProfileErrors {
  const errors: ProfileErrors = {};
  const name = profile.name.trim();
  const nameBytes = new TextEncoder().encode(name).length;
  if (nameBytes === 0 || nameBytes > 128) errors.name = "配置档名称长度必须为 1 到 128 个 UTF-8 字节。";
  try {
    normalizeObsBucketName(profile.defaultBucket);
  } catch (error) {
    errors.defaultBucket = error instanceof Error ? error.message : "OBS 默认桶无效。";
  }
  if (profile.kind === "aws_shared_profile") {
    if (profile.path.trim().length === 0) errors.path = "AWS profile 名称不能为空。";
    if (!isValidObsEndpoint(profile.endpoint)) errors.endpoint = "Endpoint 必须是无凭据、查询参数或片段的 HTTP(S) 源地址。";
    if (profile.region.trim().length === 0 || profile.region.trim().length > 128 || hasControlCharacters(profile.region)) errors.region = "Region 必须是 1 到 128 个非控制字符。";
    if (profile.caBundle.trim().length > 0 && !profile.tlsVerify) errors.caBundle = "关闭证书校验时不能同时配置 CA bundle。";
    return errors;
  }
  if (!isValidObsEndpoint(profile.endpoint)) errors.endpoint = "Endpoint 必须是无凭据、查询参数或片段的 HTTP(S) 源地址。";
  if (profile.region.trim().length === 0 || profile.region.trim().length > 128 || hasControlCharacters(profile.region)) errors.region = "Region 必须是 1 到 128 个非控制字符。";
  if (!profile.tlsVerify && profile.caBundle.trim().length > 0) errors.caBundle = "关闭证书校验时不能同时配置 CA bundle。";
  if (!isValidCredential(credentials.accessKey, 4096)) errors.accessKey = "Access Key 必须包含 1 到 4096 个非控制字符。";
  if (!isValidCredential(credentials.secretKey, 4096)) errors.secretKey = "Secret Key 必须包含 1 到 4096 个非控制字符。";
  if (credentials.securityToken !== "" && !isValidCredential(credentials.securityToken, 8192)) errors.securityToken = "Security Token 最多 8192 个非控制字符。";
  return errors;
}

function isValidObsEndpoint(value: string): boolean {
  const trimmed = value.trim();
  if (trimmed.length === 0 || trimmed.length > 2048 || hasControlCharacters(trimmed)) return false;
  try {
    const endpoint = new URL(trimmed);
    return (endpoint.protocol === "http:" || endpoint.protocol === "https:")
      && endpoint.hostname.length > 0
      && endpoint.username === ""
      && endpoint.password === ""
      && endpoint.search === ""
      && endpoint.hash === ""
      && endpoint.pathname === "/";
  } catch {
    return false;
  }
}

function isValidCredential(value: string, maximum: number): boolean {
  return value.length > 0 && value.length <= maximum && !hasControlCharacters(value);
}

function hasControlCharacters(value: string): boolean {
  return Array.from(value).some((character) => {
    const codePoint = character.codePointAt(0) ?? 0;
    return codePoint <= 31 || codePoint === 127;
  });
}

function profileKindLabel(profile: ObsProfile): string {
  if (profile.kind.kind === "managed_windows_secret") return "Windows DPAPI（旧版）";
  if (profile.kind.kind === "managed_secret") return "系统安全存储";
  if (profile.kind.kind === "aws_shared_profile") return "AWS shared profile";
  if (profile.kind.kind === "legacy_profile_selection_required") return "需要选择 AWS profile";
  return "环境变量（只读）";
}

function profileLocation(profile: ObsProfile): string {
  if (profile.kind.kind === "managed_windows_secret" || profile.kind.kind === "managed_secret") return profile.endpoint ?? "Endpoint 未设置";
  if (profile.kind.kind === "aws_shared_profile") return `${profile.endpoint ?? "Endpoint 未设置"} · profile ${profile.aws?.shared_profile?.name ?? "—"}`;
  if (profile.kind.kind === "legacy_profile_selection_required") return `需要绑定 AWS profile · ${profile.kind.legacy_config_path}`;
  return profile.endpoint ? `${profile.endpoint} · 由环境变量提供凭据` : "由 OBS_ACCESS_KEY_ID / OBS_SECRET_ACCESS_KEY / OBS_ENDPOINT 提供";
}
