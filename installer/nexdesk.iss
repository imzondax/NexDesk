; NexDesk, ZNDX Software
; Build with installer\build.ps1.
#define Exe "..\target\release\nexdesk.exe"
#define Version GetVersionNumbersString(Exe)
#define Version Copy(Version, 1, RPos(".", Version) - 1)

[Setup]
; Has the old name of ZNDX Software. Another one would install NexDesk a second time.
AppId=no.kgtech.nexdesk
AppName=NexDesk
AppVersion={#Version}
AppVerName=NexDesk {#Version}
AppPublisher=ZNDX Software
AppCopyright=© 2026 ZNDX Software
VersionInfoVersion={#Version}
; Per user, without administrator rights. The passwords and connections are per user too.
PrivilegesRequired=lowest
DefaultDirName={autopf}\NexDesk
DisableProgramGroupPage=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
OutputDir=..\target\installer
OutputBaseFilename=NexDesk-{#Version}-setup
SetupIconFile=..\assets\nexdesk.ico
UninstallDisplayIcon={app}\nexdesk.exe
UninstallDisplayName=NexDesk
WizardStyle=modern dynamic
WizardSmallImageFile=..\assets\icon.png
WizardSmallImageFileDynamicDark=..\assets\icon.png
Compression=lzma2/max
SolidCompression=yes
CloseApplications=yes
RestartApplications=no

[Languages]
Name: "en"; MessagesFile: "compiler:Default.isl"
Name: "nb"; MessagesFile: "compiler:Languages\Norwegian.isl"

[CustomMessages]
en.RemoveData=Also delete your connections and saved passwords?%n%nChoose No if you plan to install NexDesk again.
nb.RemoveData=Vil du også slette tilkoblingene og de lagrede passordene?%n%nVelg Nei hvis du skal installere NexDesk igjen.
en.RemoveFailed=Some connections or passwords could not be deleted. You can remove passwords that start with "NexDesk/" in Windows Credential Manager.
nb.RemoveFailed=Noen tilkoblinger eller passord kunne ikke slettes. Du kan fjerne passord som starter med «NexDesk/» i Windows Legitimasjonsbehandling.

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; Flags: unchecked

[Files]
Source: "{#Exe}"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\installer\THIRD-PARTY-LICENCES.txt"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\NexDesk"; Filename: "{app}\nexdesk.exe"; AppUserModelID: "no.kgtech.nexdesk"
Name: "{autodesktop}\NexDesk"; Filename: "{app}\nexdesk.exe"; AppUserModelID: "no.kgtech.nexdesk"; Tasks: desktopicon

[Run]
Filename: "{app}\nexdesk.exe"; Description: "{cm:LaunchProgram,NexDesk}"; Flags: nowait postinstall skipifsilent
; NexDesk's own update installs silently and asks for this.
Filename: "{app}\nexdesk.exe"; Flags: nowait skipifnotsilent; Check: Reopen

[Code]
function Reopen: Boolean;
begin
  Result := ExpandConstant('{param:reopen|0}') = '1';
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  ExitCode: Integer;
begin
  // A silent uninstall keeps the data.
  if (CurUninstallStep = usUninstall)
    and (SuppressibleMsgBox(CustomMessage('RemoveData'), mbConfirmation, MB_YESNO or MB_DEFBUTTON2, IDNO) = IDYES)
    and (not Exec(ExpandConstant('{app}\nexdesk.exe'), '--remove-data', '', SW_HIDE, ewWaitUntilTerminated, ExitCode) or (ExitCode <> 0)) then
    SuppressibleMsgBox(CustomMessage('RemoveFailed'), mbError, MB_OK, IDOK);
end;
