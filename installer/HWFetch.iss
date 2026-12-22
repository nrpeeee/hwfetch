#define AppName "HWFetch"
#define AppExe  "hwfetch.exe"
#ifndef AppVer
  #define AppVer "1.0.0"
#endif
#define AppNumericVer Pos("-", AppVer) > 0 ? Copy(AppVer, 1, Pos("-", AppVer) - 1) : AppVer

[Setup]
AppId={{6B1F5C0E-3D0A-4C1B-9E55-5A7F0C1D2E41}
AppName={#AppName}
AppVersion={#AppVer}
AppPublisher={#AppName}
VersionInfoVersion={#AppNumericVer}
DefaultDirName={autopf}\{#AppName}
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
OutputBaseFilename=HWFetch_setup
SetupIconFile=..\icons\app.ico
WizardStyle=modern dark
Compression=lzma2/max
SolidCompression=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
PrivilegesRequired=admin
CloseApplications=yes
UninstallDisplayIcon={app}\{#AppExe}
#ifdef SignTool
  SignTool=hwfetch $f
  SignedUninstaller=yes
#endif

[Files]
#ifdef SignTool
  Source: "..\target\release\{#AppExe}"; DestDir: "{app}"; Flags: ignoreversion signonce
#else
  Source: "..\target\release\{#AppExe}"; DestDir: "{app}"; Flags: ignoreversion
#endif
Source: "..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "THIRD_PARTY_NOTICES.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "licenses\*"; DestDir: "{app}\licenses"; Flags: ignoreversion recursesubdirs
Source: "modules\*"; DestDir: "{app}\modules"; Flags: ignoreversion recursesubdirs
Source: "PawnIO_setup.exe"; DestDir: "{tmp}"; Flags: deleteafterinstall; Tasks: pawnio

[Icons]
Name: "{group}\{#AppName}"; Filename: "{app}\{#AppExe}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExe}"; Tasks: desktopicon

[Tasks]
Name: "desktopicon"; Description: "  Create a desktop shortcut"; GroupDescription: "Additional options:"
Name: "pawnio"; Description: "  Install the PawnIO driver for CPU temperature and power sensors"; GroupDescription: "Hardware sensors:"

[Run]
Filename: "{tmp}\PawnIO_setup.exe"; Parameters: "-install -silent"; StatusMsg: "Installing PawnIO driver..."; Flags: waituntilterminated runhidden; Tasks: pawnio
Filename: "{app}\{#AppExe}"; Description: "  Launch {#AppName}"; WorkingDir: "{app}"; Flags: nowait postinstall skipifsilent runasoriginaluser

[Messages]
FinishedLabel=Setup finished. CPU sensors use the PawnIO driver (GPL-2.0, https://pawnio.eu) and its LGPL-2.1 modules.%n%nClick Finish to exit Setup.

[Code]
function FindPawnIoUninstaller(): String;
var
  InstallDir: String;
begin
  Result := '';
  if RegQueryStringValue(HKLM, 'SOFTWARE\PawnIO', 'InstallLocation', InstallDir) or
     RegQueryStringValue(HKLM, 'SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\PawnIO', 'InstallLocation', InstallDir) or
     RegQueryStringValue(HKLM32, 'SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\PawnIO', 'InstallLocation', InstallDir) then
  begin
    InstallDir := RemoveQuotes(Trim(InstallDir));
    if InstallDir <> '' then
      Result := AddBackslash(InstallDir) + 'uninstall.exe';
  end;

  if (Result = '') or not FileExists(Result) then
    Result := ExpandConstant('{commonpf}\PawnIO\uninstall.exe');
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  PawnUninstaller: String;
  ResultCode: Integer;
begin
  if (CurUninstallStep = usPostUninstall) and not UninstallSilent then
  begin
    PawnUninstaller := FindPawnIoUninstaller();
    if FileExists(PawnUninstaller) then
    begin
      if MsgBox('Do you also want to uninstall the PawnIO hardware sensor driver?' #13#10 +
                '(Choose No if other apps like FanControl or LibreHardwareMonitor use it.)',
                mbConfirmation, MB_YESNO or MB_DEFBUTTON2) = IDYES then
      begin
        Exec(PawnUninstaller, '-uninstall -silent', ExtractFileDir(PawnUninstaller), SW_HIDE, ewWaitUntilTerminated, ResultCode);
      end;
    end;
  end;
end;