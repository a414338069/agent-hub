; Agent Hub per-user Windows installer (Inno Setup 6).
; Compile through scripts\build-installer.ps1, which supplies StageDir and the
; output directory. Manual ISCC runs still default to the packaged Program dir.

#define MyAppName "Agent Hub"
#define MyAppVersion "0.5.0"
#define MyAppPublisher "Agent Hub"
#define MyAppExeName "agent-hub-desktop.exe"
#define MyAppIcon "..\assets\agent-hub.ico"

#ifndef StageDir
  #define StageDir AddBackslash(GetEnv("LOCALAPPDATA")) + "Programs\agent-hub"
#endif
#ifndef ChineseIsl
  #define ChineseIsl AddBackslash(CompilerPath) + "Languages\ChineseSimplified.isl"
#endif

[Setup]
AppId={{1761D261-5036-4DBD-86AC-AB3938637862}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppVerName={#MyAppName} {#MyAppVersion}
AppPublisher={#MyAppPublisher}
DefaultDirName={localappdata}\Programs\agent-hub
DefaultGroupName={#MyAppName}
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir=..\dist
OutputBaseFilename=AgentHub-Setup-win-x64
SetupIconFile={#MyAppIcon}
UninstallDisplayIcon={app}\agent-hub.ico
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
CloseApplications=yes
RestartApplications=no
UsePreviousAppDir=yes
AllowNoIcons=yes

[Languages]
#if FileExists(ChineseIsl)
Name: "chinesesimplified"; MessagesFile: "{#ChineseIsl}"
#endif
Name: "english"; MessagesFile: "compiler:Default.isl"

[CustomMessages]
english.LaunchAgentHub=Launch Agent Hub after installation
#if FileExists(ChineseIsl)
chinesesimplified.LaunchAgentHub=安装完成后启动 Agent Hub
#endif
english.AdditionalTasks=Additional tasks
#if FileExists(ChineseIsl)
chinesesimplified.AdditionalTasks=附加任务
#endif

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "launchapp"; Description: "{cm:LaunchAgentHub}"; GroupDescription: "{cm:AdditionalTasks}"

[Files]
Source: "{#StageDir}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs
Source: "{#MyAppIcon}"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; WorkingDir: "{app}"; IconFilename: "{app}\agent-hub.ico"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; WorkingDir: "{app}"; IconFilename: "{app}\agent-hub.ico"; Tasks: desktopicon

[Run]
Filename: "{app}\{#MyAppExeName}"; Description: "{cm:LaunchAgentHub}"; WorkingDir: "{app}"; Flags: nowait shellexec skipifsilent; Tasks: launchapp
