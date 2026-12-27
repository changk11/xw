; xw Inno Setup 安装脚本
; 编译：ISCC.exe /Qp installer\xw.iss
; 产物：dist\xw-v<版本>-windows-x64-setup.exe
; 开机自启动由应用内「设置」页开关管理（HKCU\...\Run\Xw），安装器不写入启动项。
; 说明：按用户安装（无需管理员权限），默认目录 %LOCALAPPDATA%\Programs\xw。

#define MyAppName "xw"
#define MyAppVersion "0.1.0"
#define MyAppPublisher "changk11"
#define MyAppURL "https://github.com/changk11/xw"
#define MyAppExeName "xw.exe"
#define MyAppId "E0540860-C6FB-4D78-A4CE-5018DB9FE83D"

[Setup]
AppId={{E0540860-C6FB-4D78-A4CE-5018DB9FE83D}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppVerName={#MyAppName} {#MyAppVersion}
AppPublisher={#MyAppPublisher}
AppPublisherURL={#MyAppURL}
AppSupportURL={#MyAppURL}/issues
AppUpdatesURL={#MyAppURL}/releases
VersionInfoVersion={#MyAppVersion}.0
VersionInfoProductName={#MyAppName}
VersionInfoProductVersion={#MyAppVersion}
VersionInfoCompany={#MyAppPublisher}
VersionInfoDescription={#MyAppName} Setup
VersionInfoCopyright=Copyright (C) 2026 {#MyAppPublisher}
DefaultDirName={localappdata}\Programs\{#MyAppName}
DefaultGroupName={#MyAppName}
DisableProgramGroupPage=yes
DisableWelcomePage=no
AllowNoIcons=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
OutputDir=..\dist
OutputBaseFilename=xw-v{#MyAppVersion}-windows-x64-setup
SetupIconFile=..\assets\app.ico
UninstallDisplayIcon={app}\{#MyAppExeName}
UninstallDisplayName={#MyAppName}
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern
CloseApplications=yes
RestartApplications=no
SetupLogging=yes

[Languages]
Name: "chinesesimplified"; MessagesFile: "compiler:Languages\ChineseSimplified.isl"
Name: "english"; MessagesFile: "compiler:Default.isl"

[CustomMessages]
chinesesimplified.DesktopIcon=创建桌面快捷方式
chinesesimplified.StartMenuUninstall=卸载 xw
chinesesimplified.LaunchApp=安装完成后运行 xw
chinesesimplified.AppComment=xw 桌面资讯助手
chinesesimplified.RemoveData=是否同时删除 xw 的个人数据（订阅源、收藏、稍后阅读、设置和本地缓存）？%n%n选择“否”将保留数据，重新安装后可继续使用。
english.DesktopIcon=Create a desktop shortcut
english.StartMenuUninstall=Uninstall xw
english.LaunchApp=Launch xw after installation
english.AppComment=xw desktop news assistant
english.RemoveData=Also delete your xw personal data (sources, favorites, read-later items, settings and local cache)?%n%nChoose No to keep the data so it is available after reinstalling.

[Tasks]
Name: "desktopicon"; Description: "{cm:DesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "..\target\release\{#MyAppExeName}"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; WorkingDir: "{app}"; Comment: "{cm:AppComment}"
Name: "{autoprograms}\{cm:StartMenuUninstall}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; WorkingDir: "{app}"; Comment: "{cm:AppComment}"; Tasks: desktopicon

[Run]
Filename: "{app}\{#MyAppExeName}"; Description: "{cm:LaunchApp}"; Flags: nowait postinstall skipifsilent

[UninstallRun]
Filename: "{sys}\taskkill.exe"; Parameters: "/F /IM {#MyAppExeName}"; Flags: runhidden; RunOnceId: "StopXw"

[UninstallDelete]
Type: dirifempty; Name: "{app}"

[Code]
var
  RemoveUserData: Boolean;
  RunValue: String;

function InitializeUninstall(): Boolean;
begin
  Result := True;
  RemoveUserData :=
    SuppressibleMsgBox(CustomMessage('RemoveData'), mbConfirmation,
      MB_YESNO or MB_DEFBUTTON2, IDNO) = IDYES;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usPostUninstall then
  begin
    if RegQueryStringValue(HKEY_CURRENT_USER,
      'Software\Microsoft\Windows\CurrentVersion\Run', 'Xw', RunValue) then
      RegDeleteValue(HKEY_CURRENT_USER,
        'Software\Microsoft\Windows\CurrentVersion\Run', 'Xw');
    if RemoveUserData then
      DelTree(ExpandConstant('{localappdata}\Xw'), True, True, True);
  end;
end;
