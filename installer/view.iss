; View's installer: a normal Windows setup wizard, for the current user, with no admin rights.
;
; Build it with scripts/package-windows.ps1, which passes the version and the built exe:
;   ISCC.exe /DAppVersion=1.0.0 /DSourceExe=..\target\release\view.exe /DSourcePicker=..\target\release\viewpick.dll installer\view.iss

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif
#ifndef SourceExe
  #define SourceExe "..\target\release\view.exe"
#endif
; The library other apps load when View shows their Open and Save dialogs.
#ifndef SourcePicker
  #define SourcePicker "..\target\release\viewpick.dll"
#endif

#define AppName "View"
#define AppExe "view.exe"

[Setup]
; Never change this: Windows knows the installed app by it, for upgrades and uninstalling.
AppId={{D72B16CC-5FED-4EDC-89D0-FE91CEDCCE51}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisher=Beroris
AppPublisherURL=https://github.com/Beroris/view
AppSupportURL=https://github.com/Beroris/view/issues
AppComments=A light, fast file explorer.
VersionInfoVersion={#AppVersion}
VersionInfoDescription={#AppName} Setup
; Per user: no admin prompt.
PrivilegesRequired=lowest
DefaultDirName={localappdata}\Programs\{#AppName}
DisableDirPage=yes
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
DisableWelcomePage=no
UninstallDisplayIcon={app}\{#AppExe}
UninstallDisplayName={#AppName}
SetupIconFile=..\platforms\windows\res\files.ico
WizardStyle=modern
WizardSizePercent=100
WizardSmallImageFile=..\assets\files-icon.png
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.17763
Compression=lzma2/max
SolidCompression=yes
OutputDir=..\dist
OutputBaseFilename=View-{#AppVersion}-Setup
; View is closed by the code below, so Windows' "close these apps" page isn't needed.
CloseApplications=no
RestartApplications=no
; It registers for image files, so Explorer is told to look again.
ChangesAssociations=yes

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
; What View can take over from Windows comes first. Folders start ticked the first time View is
; installed; the rest are off unless they're ticked. The same switches are in View's settings
; (General, Use View for), to turn on or off later. Over a View that's already installed the
; first two start unticked every time, so an update only changes them if they're ticked again
; there and then.
Name: "folders"; Description: "Open folders in View instead of File Explorer (a small helper starts when you sign in)"; GroupDescription: "Options:"; Flags: checkedonce
Name: "dialogs"; Description: "Use View for other apps' Open and Save dialogs"; GroupDescription: "Options:"; Flags: unchecked checkedonce
Name: "spacepreview"; Description: "Preview files with Space in File Explorer too (starts when you sign in)"; GroupDescription: "Options:"; Flags: unchecked
Name: "desktopicon"; Description: "Put a shortcut on the desktop"; GroupDescription: "Options:"; Flags: unchecked

[Files]
Source: "{#SourceExe}"; DestDir: "{app}"; DestName: "{#AppExe}"; Flags: ignoreversion
; No app loads this copy: View hands them one of their own (see `take_dialogs`), so this one
; can always be replaced.
Source: "{#SourcePicker}"; DestDir: "{app}"; DestName: "viewpick.dll"; Flags: ignoreversion

[Icons]
; View's shortcuts open its file browser; the viewer opens when a file is opened. They have the
; browser's icon (the first in the exe, and the second) and its taskbar ID: Windows matches them to the browser's
; windows either way, and the taskbar button takes the shortcut's icon over the window's own.
Name: "{userprograms}\{#AppName}"; Filename: "{app}\{#AppExe}"; Parameters: "--files"; Comment: "Browse and view your files"; IconFilename: "{app}\{#AppExe}"; IconIndex: 1; AppUserModelID: "Beroris.View.Files"
Name: "{userdesktop}\{#AppName}"; Filename: "{app}\{#AppExe}"; Parameters: "--files"; Comment: "Browse and view your files"; IconFilename: "{app}\{#AppExe}"; IconIndex: 1; AppUserModelID: "Beroris.View.Files"; Tasks: desktopicon

[Registry]
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "View Space preview"; ValueData: """{app}\{#AppExe}"" --space-preview"; Tasks: spacepreview; Flags: uninsdeletevalue
; View appears in "Open with" and in Settings > Apps > Default apps for the types it opens. The
; types themselves are registered by View (view.exe --register, below), which also takes the ones
; nothing else on the machine opens, and gives them back when an app for them turns up. Windows
; doesn't let an app make itself the default otherwise; people choose it there, and the last page
; offers to take them straight to it.
Root: HKCU; Subkey: "Software\RegisteredApplications"; ValueType: string; ValueName: "{#AppName}"; ValueData: "Software\{#AppName}\Capabilities"; Flags: uninsdeletevalue
Root: HKCU; Subkey: "Software\{#AppName}"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\{#AppName}\Capabilities"; ValueType: string; ValueName: "ApplicationName"; ValueData: "{#AppName}"
Root: HKCU; Subkey: "Software\{#AppName}\Capabilities"; ValueType: string; ValueName: "ApplicationDescription"; ValueData: "A fast viewer for pictures, videos, music, documents and 3D models."
Root: HKCU; Subkey: "Software\{#AppName}\Capabilities"; ValueType: string; ValueName: "ApplicationIcon"; ValueData: """{app}\{#AppExe}"",-3"
Root: HKCU; Subkey: "Software\Classes\Applications\{#AppExe}"; Flags: uninsdeletekey

[Run]
; The file types View opens, with its icons for them, in the style picked in View's menu.
Filename: "{app}\{#AppExe}"; Parameters: "--register"; Flags: runhidden waituntilterminated
; Folders, if that was ticked by someone (see TickedByHand).
Filename: "{app}\{#AppExe}"; Parameters: "--folders on"; Flags: runhidden waituntilterminated; Tasks: folders; Check: TickedByHand('folders')
; Open and Save dialogs, the same way. When it wasn't ticked, the switch stays as it was set in
; View, and --register, above, has brought the library up to date where it's on.
Filename: "{app}\{#AppExe}"; Parameters: "--picker on"; Flags: runhidden waituntilterminated; Tasks: dialogs; Check: TickedByHand('dialogs')
; Space preview, if it's on (from this install or from View's menu): start it again now, since
; installing closed it.
Filename: "{app}\{#AppExe}"; Parameters: "--space-preview"; Flags: nowait runasoriginaluser; Check: SpacePreviewOn
; An update asked for from View's menu: open View again, on the file it was showing.
Filename: "{app}\{#AppExe}"; Parameters: "{code:ReopenArgs}"; Flags: nowait; Check: Reopening
Filename: "{app}\{#AppExe}"; Parameters: "--files"; Description: "Start {#AppName} now"; Flags: postinstall nowait skipifsilent
Filename: "ms-settings:defaultapps?registeredAppUser={#AppName}"; Description: "Choose which photos and other files open in {#AppName}"; Flags: postinstall shellexec nowait skipifsilent unchecked

[UninstallDelete]
Type: dirifempty; Name: "{app}"
; The copies of the dialog library that other apps loaded: --unregister removes them, and
; this takes the folders they were in.
Type: dirifempty; Name: "{localappdata}\{#AppName}\picker"
; The names of files kept for quick searching.
Type: filesandordirs; Name: "{localappdata}\{#AppName}\search"
Type: dirifempty; Name: "{localappdata}\{#AppName}"

[Code]
{ Asks every open View window to close, so the exe can be replaced or removed, then waits until
  the last View process has gone. False if a file window is staying open, such as one with text
  that isn't saved. }
function QuitView(): Boolean;
var
  Code: Integer;
  I: Integer;
  Exe: String;
begin
  Result := True;
  Exe := ExpandConstant('{app}\{#AppExe}');
  if FileExists(Exe) and Exec(Exe, '--quit', '', SW_HIDE, ewWaitUntilTerminated, Code) and (Code = 3) then
  begin
    Result := False;
    Exit;
  end;
  { Every running View holds this, so it's gone when the last one is. }
  for I := 1 to 50 do
  begin
    if not CheckForMutexes('Local\View.Running') then
      Break;
    Sleep(100);
  end;
end;

function SpacePreviewOn(): Boolean;
begin
  Result := RegValueExists(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Run', 'View Space preview');
end;

{ The ticks for folders and for Open and Save dialogs only count when someone ticked them: in
  the wizard, or by naming them on the command line (/MERGETASKS=dialogs). An update installed silently carries
  the last install's ticks along, and mustn't turn back on what's since been turned off in View. }
function TickedByHand(Task: String): Boolean;
begin
  Result := (not WizardSilent()) or (Pos(Task, Lowercase(ExpandConstant('{param:TASKS|}') + ExpandConstant('{param:MERGETASKS|}'))) > 0);
end;

{ View's own updater passes /REOPEN=1, and /REOPENFILE= with the file that was open; from the
  file browser, /REOPENBROWSER=1 too, and the file is its folder. }
function Reopening(): Boolean;
begin
  Result := ExpandConstant('{param:REOPEN|0}') = '1';
end;

function ReopenArgs(Param: String): String;
var
  OpenFile: String;
begin
  Result := '--updated';
  if ExpandConstant('{param:REOPENBROWSER|0}') = '1' then
    Result := Result + ' --files';
  OpenFile := ExpandConstant('{param:REOPENFILE|}');
  { A drive ends in a backslash, which would take the quote after it for part of the name. }
  if Copy(OpenFile, Length(OpenFile), 1) = '\' then
    OpenFile := OpenFile + '\';
  if OpenFile <> '' then
    Result := Result + ' "' + OpenFile + '"';
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  Result := '';
  if not QuitView() then
    Result := 'A file is still open in View. Save it or close its window, then try again.';
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  Code: Integer;
begin
  if CurUninstallStep = usUninstall then
  begin
    QuitView();
    { Gives back the file types View took, and folders and Open and Save dialogs if View had
      those, before the registry entries below go. }
    Exec(ExpandConstant('{app}\{#AppExe}'), '--unregister', '', SW_HIDE, ewWaitUntilTerminated, Code);
    { Space preview may have been turned on from View's menu rather than here. }
    RegDeleteValue(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Run', 'View Space preview');
    { The helper behind "Open folders in View": --unregister takes it out, and this makes sure. }
    RegDeleteValue(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Run', 'View folders');
  end;
  if (CurUninstallStep = usPostUninstall) and DirExists(ExpandConstant('{userappdata}\{#AppName}')) and not UninstallSilent() then
  begin
    if MsgBox('Also remove your View settings?' #13#10#13#10 'This also deletes the copies View keeps of text you edited and hadn''t saved. Keep them if you might install View again.', mbConfirmation, MB_YESNO or MB_DEFBUTTON2) = IDYES then
      DelTree(ExpandConstant('{userappdata}\{#AppName}'), True, True, True);
  end;
end;
