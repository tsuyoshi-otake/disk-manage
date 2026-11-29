; disk-manage installer (Inno Setup 6.6+). Built by scripts\build-installer.ps1,
; which passes AppVersion from Cargo.toml and checks that the payload exists.
;
; Modelled on sakura-input's installer/setup.iss. What matters here:
; - The GUI runs elevated and starts partmove.exe / ssdclone.exe from its own
;   folder, so that folder must not be writable by standard users: the install
;   directory is restricted to Program Files (both on the directory page and
;   in PrepareToInstall, which also covers /DIR= and silent installs).
; - partmove / ssdclone may be in the middle of moving a partition. A move is
;   crash-safe through its journal, but Setup and Uninstall still refuse to
;   run while either is alive rather than replacing or deleting the exe of a
;   running disk operation.
; - Logs (%ProgramData%\disk-manage\logs) and journals are user data and are
;   never removed by Uninstall: a journal is what lets an interrupted move
;   resume.

; `WizardStyle=modern dynamic` (follows the Windows light/dark theme)
#if Ver < EncodeVer(6, 6, 0)
  #error Inno Setup 6.6 or later is required
#endif
#ifndef AppVersion
  #error AppVersion is not defined: build with scripts\build-installer.ps1
#endif
#ifndef PayloadDir
  #define PayloadDir "..\target\release"
#endif
#ifndef GuiDir
  #define GuiDir "..\gui\target\release"
#endif

[Languages]
Name: "ja"; MessagesFile: "compiler:Languages\Japanese.isl"
Name: "en"; MessagesFile: "compiler:Default.isl"

[Messages]
ja.WelcomeLabel1=disk-manage のセットアップ
ja.WelcomeLabel2=パーティションの移動・「C: を広げる」・OS の SSD 移行を行う disk-manage をインストールします。%n%nディスクを操作するツールです。使う前に必ずバックアップを取ってください。
ja.SelectDirLabel3=インストール先は Program Files 内のフォルダーでなければなりません。
ja.FinishedHeadingLabel=disk-manage の準備ができました
ja.FinishedLabel=disk-manage のインストールが完了しました。スタートメニューから起動できます。
ja.FinishedLabelNoIcons=disk-manage のインストールが完了しました。

en.WelcomeLabel1=Set up disk-manage
en.WelcomeLabel2=This installs disk-manage: move partitions, grow C:, and migrate Windows to another SSD.%n%nThis tool modifies disks. Always back up first.
en.SelectDirLabel3=The installation folder must be inside Program Files.
en.FinishedHeadingLabel=disk-manage is ready
en.FinishedLabel=disk-manage was installed. Start it from the Start menu.
en.FinishedLabelNoIcons=disk-manage was installed.

[CustomMessages]
ja.AppDescription=ディスクとパーティションの管理 (GUI)
ja.DirMustBeUnderProgramFiles=セキュリティ上の理由から、インストール先は Program Files 内のフォルダーでなければなりません。%n%ndisk-manage は管理者権限で動き、同じフォルダーにあるツールを実行します。標準ユーザーが書き換えられる場所に置くと、そのツールを差し替えられてしまいます。
ja.UnsafeInstallLocation=このインストール先は Program Files の外にあるため使えません。以前のバージョンを Program Files 以外に置いた場合は、先にアンインストールしてから入れ直してください。
ja.DiskOperationRunning=partmove または ssdclone が実行中です (ディスク操作の途中の可能性があります)。%n%n終わるまで待ってから、もう一度実行してください。中断した移動は GUI の「中断した作業を再開」で続けられます。
ja.WebView2Missing=Microsoft Edge WebView2 ランタイムが見つかりません。disk-manage の画面表示に必要です。%n%nインストールは続けますが、起動する前に次のページから「エバーグリーン ブートストラップ」を入れてください:%nhttps://developer.microsoft.com/microsoft-edge/webview2/
ja.LaunchApp=disk-manage を起動する

en.AppDescription=Disk and partition management (GUI)
en.DirMustBeUnderProgramFiles=For security, disk-manage must be installed in a folder inside Program Files.%n%ndisk-manage runs as administrator and starts the tools in its own folder; a location standard users can modify would let them replace those tools.
en.UnsafeInstallLocation=This install location is outside Program Files and cannot be used. If an earlier version was installed elsewhere, uninstall it first, then install again.
en.DiskOperationRunning=partmove or ssdclone is running (a disk operation may be in progress).%n%nWait until it finishes, then run this again. An interrupted move can be continued from "Resume" in the GUI.
en.WebView2Missing=The Microsoft Edge WebView2 Runtime was not found. disk-manage needs it to display its window.%n%nSetup will continue; before starting disk-manage, install the "Evergreen Bootstrapper" from:%nhttps://developer.microsoft.com/microsoft-edge/webview2/
en.LaunchApp=Start disk-manage

[Setup]
; AppId keys upgrade detection and the Add/Remove Programs entry. Generated
; once; changing it makes the next version install side by side.
AppId={{0B5E8D0C-6F3A-4C55-9E57-2D8A4B1F7C21}
AppName=disk-manage
AppVersion={#AppVersion}
AppVerName=disk-manage {#AppVersion}
AppPublisher=tsuyoshi-otake
AppPublisherURL=https://github.com/tsuyoshi-otake/disk-manage
AppSupportURL=https://github.com/tsuyoshi-otake/disk-manage/issues
AppUpdatesURL=https://github.com/tsuyoshi-otake/disk-manage/releases
VersionInfoVersion={#AppVersion}
VersionInfoProductVersion={#AppVersion}
VersionInfoDescription=disk-manage Setup
LanguageDetectionMethod=uilanguage
ShowLanguageDialog=no
LicenseFile=..\LICENSE-MIT
DefaultDirName={autopf}\disk-manage
DefaultGroupName=disk-manage
DisableProgramGroupPage=yes
PrivilegesRequired=admin
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
; Windows 10 1809: the oldest release the WebView2 runtime supports
MinVersion=10.0.17763
OutputDir=out
OutputBaseFilename=disk-manage-v{#AppVersion}-setup
Compression=lzma2/max
SolidCompression=yes
SetupIconFile=..\gui\icons\icon.ico
UninstallDisplayIcon={app}\disk-manage-gui.exe
UninstallDisplayName=disk-manage
WizardStyle=modern dynamic
WizardImageFile=assets\wizard.png
WizardSmallImageFile=assets\wizard-small.png
WizardImageAlphaFormat=defined
DisableWelcomePage=no
; the GUI is closed through the Restart Manager on upgrade; the CLIs are
; refused in PrepareToInstall before that point
CloseApplications=yes
RestartApplications=no

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#GuiDir}\disk-manage-gui.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#PayloadDir}\partmove.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#PayloadDir}\ssdclone.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\README.en.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\docs\recovery.md"; DestDir: "{app}\docs"; Flags: ignoreversion
Source: "..\docs\recovery.en.md"; DestDir: "{app}\docs"; Flags: ignoreversion
Source: "..\LICENSE-MIT"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE-APACHE"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\disk-manage"; Filename: "{app}\disk-manage-gui.exe"; Comment: "{cm:AppDescription}"
Name: "{autodesktop}\disk-manage"; Filename: "{app}\disk-manage-gui.exe"; Comment: "{cm:AppDescription}"; Tasks: desktopicon

[Run]
; shellexec: the GUI's manifest requires elevation, so start it like Explorer would
Filename: "{app}\disk-manage-gui.exe"; Description: "{cm:LaunchApp}"; Flags: nowait postinstall skipifsilent shellexec
; the GUI's 「今すぐ更新」 (gui/src/update.rs) runs this setup /SILENT /RELAUNCH and
; exits: start the new GUI once the files are in
Filename: "{app}\disk-manage-gui.exe"; Flags: nowait shellexec; Check: RelaunchRequested

[UninstallDelete]
; the updater's staging folder: downloaded installer, trust-state.txt, logs
Type: filesandordirs; Name: "{app}\update"

[Code]

function RelaunchRequested(): Boolean;
var
  I: Integer;
begin
  Result := False;
  for I := 1 to ParamCount do
    if CompareText(ParamStr(I), '/RELAUNCH') = 0 then
      Result := True;
end;

function InstallDirIsSafe(const Dir: String): Boolean;
var
  ProgramFiles, Normalized: String;
begin
  { ExpandFileName resolves "." and ".." so "C:\Program Files\..\x" cannot
    pass the prefix compare; the trailing backslash keeps
    "C:\Program FilesX" from matching. }
  ProgramFiles := AddBackslash(ExpandFileName(ExpandConstant('{autopf}')));
  Normalized := AddBackslash(ExpandFileName(Dir));
  Result := (Length(Normalized) > Length(ProgramFiles)) and
    (CompareText(Copy(Normalized, 1, Length(ProgramFiles)), ProgramFiles) = 0);
end;

function DiskOperationRunning(): Boolean;
var
  Wmi, Procs: Variant;
begin
  Result := False;
  try
    Wmi := CreateOleObject('WbemScripting.SWbemLocator');
    Procs := Wmi.ConnectServer('.', 'root\CIMV2').ExecQuery(
      'SELECT ProcessId FROM Win32_Process WHERE Name = ''partmove.exe'' OR Name = ''ssdclone.exe''');
    Result := Procs.Count > 0;
  except
    { WMI unavailable: do not block, the move itself is journaled }
    Log('process check failed: ' + GetExceptionMessage);
  end;
end;

const
  WebView2ClientKey = 'SOFTWARE\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}';

function WebView2Installed(): Boolean;
var
  Version: String;
begin
  { per-machine runtime (32-bit view, as the runtime's own installer writes
    it), then per-user; a "0.0.0.0" pv means uninstalled }
  Result :=
    (RegQueryStringValue(HKLM32, WebView2ClientKey, 'pv', Version) and (Version <> '') and (Version <> '0.0.0.0')) or
    (RegQueryStringValue(HKCU, WebView2ClientKey, 'pv', Version) and (Version <> '') and (Version <> '0.0.0.0'));
end;

function NextButtonClick(CurPageID: Integer): Boolean;
begin
  Result := True;
  if (CurPageID = wpSelectDir) and not InstallDirIsSafe(WizardDirValue()) then
  begin
    SuppressibleMsgBox(ExpandConstant('{cm:DirMustBeUnderProgramFiles}'), mbCriticalError, MB_OK, IDOK);
    Result := False;
  end;
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  Result := '';
  { the directory page is skipped on upgrades and silent /DIR= installs }
  if not InstallDirIsSafe(ExpandConstant('{app}')) then
    Result := ExpandConstant('{cm:UnsafeInstallLocation}')
  else if DiskOperationRunning() then
    Result := ExpandConstant('{cm:DiskOperationRunning}');
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if (CurStep = ssPostInstall) and not WebView2Installed() then
    SuppressibleMsgBox(ExpandConstant('{cm:WebView2Missing}'), mbInformation, MB_OK, IDOK);
end;

function InitializeUninstall(): Boolean;
begin
  Result := not DiskOperationRunning();
  if not Result then
    SuppressibleMsgBox(ExpandConstant('{cm:DiskOperationRunning}'), mbCriticalError, MB_OK, IDOK);
end;
