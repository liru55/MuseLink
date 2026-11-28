import { useLanguage } from "@/lib/i18n";
import FileAccessPanel from "@/components/file-access-panel";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Card, CardContent } from "@/components/ui/card";
import { Separator } from "@/components/ui/separator";
import { Switch } from "@/components/ui/switch";
import type { Confirmation } from "@/components/feedback";
import type { BridgeModel } from "@/lib/use-bridge";

export default function Roots({
  bridge,
  guided,
  guiding,
  onAccessSaved,
  confirm,
}: {
  bridge: BridgeModel;
  guided: boolean;
  guiding: boolean;
  onAccessSaved: () => void;
  confirm: (value: Confirmation) => void;
}) {
  const { t } = useLanguage();
  const snapshot = bridge.snapshot;
  if (!snapshot) return null;

  const busy = !!bridge.busy;
  const execEnabled = snapshot.exec_enabled;
  const execSessions = snapshot.exec_sessions;
  const termEnabled = snapshot.terminal_enabled;
  const termSessions = snapshot.term_sessions;
  const guiEnabled = snapshot.gui_enabled;
  const guiSessions = snapshot.gui_sessions;

  return (
    <div className="page-stack">
      <Card>
        <CardContent className="flex flex-col gap-5">
          <FileAccessPanel bridge={bridge} snapshot={snapshot} guided={guided} onSaved={onAccessSaved} />
          {!guided && !guiding && snapshot.agent_enabled ? (
            <>
              <Separator />
              <div className="flex flex-col gap-2.5 rounded-md border px-3.5 py-3">
                <div className="flex items-start justify-between gap-3">
                  <div className="flex min-w-0 flex-col gap-1.5">
                    <div className="flex flex-wrap items-center gap-2">
                      <label htmlFor="exec-enabled-switch" className="text-sm font-medium text-foreground">
                        {t("允许 Muse 执行本机命令")}
                      </label>
                      <Badge variant="outline">{execEnabled ? t("写受限沙箱") : t("已关闭")}</Badge>
                    </div>
                    <p className="text-caption text-muted-foreground">
                      {t("开启后，Muse 可在已授权的非敏感项目文件夹内调用常见开发工具（如 git、cargo、pnpm、python）以及受控 PowerShell/cmd。命令默认运行在 Windows 写受限沙箱中（仅允许写入当前项目目录与隔离临时目录，且受内存、进程数与超时约束）；首次在项目内使用 Shell、安装依赖、推送远端、触碰敏感目录或请求跳出沙箱时，本机将弹出审批窗由你确认。关闭开关会立即停用并终止运行中的命令。")}
                    </p>
                  </div>
                  <Switch
                    id="exec-enabled-switch"
                    checked={execEnabled}
                    disabled={busy}
                    onCheckedChange={(next) => {
                      if (next) {
                        confirm({
                          title: t("开启 Muse 本机命令执行？"),
                          description: t("开启后，持有当前 Muse 专用令牌的请求可在授权项目文件夹内运行开发工具与受控 PowerShell/cmd（默认限制于 Windows 写受限沙箱）。高风险与敏感目录操作仍需本机弹窗确认。开启后请重新复制接入说明发给 Muse。"),
                          action: t("开启命令执行"),
                          execute: async () => (await bridge.run(t("正在开启命令执行"), "set_exec_enabled", { enabled: true }, t("命令执行已开启，可重新复制接入说明发给 Muse"))).ok,
                        });
                      } else {
                        void bridge.run(t("正在关闭命令执行"), "set_exec_enabled", { enabled: false }, t("命令执行已关闭"));
                      }
                    }}
                  />
                </div>
                {termEnabled && termSessions.length > 0 ? (
                  <div className="flex flex-col gap-2 border-t pt-3">
                    <span className="text-caption text-muted-foreground">
                      {t("当前有 {0} 个终端会话", termSessions.length)}
                    </span>
                    {termSessions.map((session) => (
                      <div key={session.session_id} className="flex flex-wrap items-center justify-between gap-2">
                        <code className="min-w-0 break-all text-caption text-foreground">
                          {session.shell_display} · {session.workspace_path}
                        </code>
                        <Button
                          size="sm"
                          variant="ghost"
                          className="text-status-error hover:text-status-error"
                          disabled={busy}
                          onClick={() => void bridge.run(t("正在结束终端会话"), "close_term_session", { id: session.session_id }, t("已结束该终端会话"))}
                        >
                          {t("结束会话")}
                        </Button>
                      </div>
                    ))}
                  </div>
                ) : null}
                {execEnabled && execSessions.length > 0 ? (
                  <div className="flex flex-wrap items-center justify-between gap-2 border-t pt-3">
                    <span className="text-caption text-muted-foreground">
                      {t("本会话已免打扰放行 {0} 个项目目录", execSessions.length)}
                    </span>
                    <Button
                      size="sm"
                      variant="ghost"
                      className="text-status-error hover:text-status-error"
                      disabled={busy}
                      onClick={() => void bridge.run(t("正在收回会话授权"), "revoke_exec_sessions", undefined, t("已收回所有项目会话执行授权"))}
                    >
                      {t("收回会话授权")}
                    </Button>
                  </div>
                ) : null}
              </div>
              <div className="flex flex-col gap-2.5 rounded-md border px-3.5 py-3">
                <div className="flex items-start justify-between gap-3">
                  <div className="flex min-w-0 flex-col gap-1.5">
                    <div className="flex flex-wrap items-center gap-2">
                      <label htmlFor="term-enabled-switch" className="text-sm font-medium text-foreground">
                        {t("允许 Muse 使用本机终端")}
                      </label>
                      <Badge variant="outline">{termEnabled ? t("无沙箱（高风险）") : t("已关闭")}</Badge>
                    </div>
                    <p className="text-caption text-muted-foreground">
                      {t("开启后，Muse 可在已授权目录内打开交互式终端会话。终端不运行在写受限沙箱中，因此每次开启会话都必须在本机弹窗确认，并会显示要运行的 shell 与目录；会话空闲 30 分钟或持续 8 小时后自动结束。默认 shell 跟随 Windows Terminal 的默认配置。关闭开关会立即终止所有终端会话。")}
                    </p>
                  </div>
                  <Switch
                    id="term-enabled-switch"
                    checked={termEnabled}
                    disabled={busy}
                    onCheckedChange={(next) => {
                      if (next) {
                        confirm({
                          title: t("开启 Muse 本机终端？"),
                          description: t("开启后，持有当前 Muse 专用令牌的请求可申请打开终端会话。每次开启都会在本机弹窗显示要运行的 shell 与目录，由你确认后才会启动。终端无沙箱，请谨慎放行。"),
                          action: t("开启终端"),
                          execute: async () => (await bridge.run(t("正在开启终端"), "set_terminal_enabled", { enabled: true }, t("终端已开启"))).ok,
                        });
                      } else {
                        void bridge.run(t("正在关闭终端"), "set_terminal_enabled", { enabled: false }, t("终端已关闭，现有会话已终止"));
                      }
                    }}
                  />
                </div>
              </div>
              <div className="flex flex-col gap-2.5 rounded-md border px-3.5 py-3">
                <div className="flex items-start justify-between gap-3">
                  <div className="flex min-w-0 flex-col gap-1.5">
                    <div className="flex flex-wrap items-center gap-2">
                      <label htmlFor="gui-enabled-switch" className="text-sm font-medium text-foreground">
                        {t("允许 Muse 操作本机画面")}
                      </label>
                      <Badge variant="outline">{guiEnabled ? t("高风险") : t("已关闭")}</Badge>
                    </div>
                    <p className="text-caption text-muted-foreground">
                      {t("开启后，Muse 可申请查看本机画面并发送鼠标与键盘输入（例如操作只能通过画面使用的应用）。每次开启会话都必须在本机弹窗确认，会话空闲 5 分钟或持续 15 分钟后自动结束。截图只在内存中生成并返回，不会保存到本机磁盘。关闭开关会立即终止所有画面操作会话。")}
                    </p>
                  </div>
                  <Switch
                    id="gui-enabled-switch"
                    checked={guiEnabled}
                    disabled={busy}
                    onCheckedChange={(next) => {
                      if (next) {
                        confirm({
                          title: t("开启 Muse 画面操作？"),
                          description: t("开启后，持有当前 Muse 专用令牌的请求可申请画面操作会话。每次开启都会在本机弹窗确认，确认后 Muse 才能看到画面并发送输入。画面可能包含隐私内容，请谨慎放行。"),
                          action: t("开启画面操作"),
                          execute: async () => (await bridge.run(t("正在开启画面操作"), "set_gui_enabled", { enabled: true }, t("画面操作已开启"))).ok,
                        });
                      } else {
                        void bridge.run(t("正在关闭画面操作"), "set_gui_enabled", { enabled: false }, t("画面操作已关闭，现有会话已终止"));
                      }
                    }}
                  />
                </div>
                {guiEnabled && guiSessions.length > 0 ? (
                  <div className="flex flex-col gap-2 border-t pt-3">
                    <span className="text-caption text-muted-foreground">
                      {t("当前有 {0} 个画面操作会话", guiSessions.length)}
                    </span>
                    {guiSessions.map((session) => (
                      <div key={session.session_id} className="flex flex-wrap items-center justify-between gap-2">
                        <code className="min-w-0 break-all text-caption text-foreground">
                          {session.session_id} · {session.created_at}
                        </code>
                        <Button
                          size="sm"
                          variant="ghost"
                          className="text-status-error hover:text-status-error"
                          disabled={busy}
                          onClick={() => void bridge.run(t("正在结束画面操作会话"), "close_gui_session", { id: session.session_id }, t("已结束该画面操作会话"))}
                        >
                          {t("结束会话")}
                        </Button>
                      </div>
                    ))}
                  </div>
                ) : null}
              </div>
            </>
          ) : null}
        </CardContent>
      </Card>
    </div>
  );
}
