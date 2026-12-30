; Build with ISCC /DStageDir="..." /DMyAppVersion="0.3.0" RWSM-Setup.iss
#ifndef MyAppVersion
  #define MyAppVersion "0.3.0"
#endif
#ifndef AppIdValue
  #define AppIdValue "{{67913C62-4A19-41E9-840B-8B8E5CC61E2C}"
#endif
#ifndef StageDir
  #define StageDir SourcePath + "..\dist\RWSM-" + MyAppVersion + "-win64"
#endif
#ifndef OutputName
  #define OutputName "RWSM-Setup-" + MyAppVersion
#endif

[Setup]
AppId={#AppIdValue}
AppName=RWSM
AppVersion={#MyAppVersion}
AppPublisher=MaxismoNotFound
DefaultDirName={localappdata}\Programs\RWSM
DefaultGroupName=RWSM
UsePreviousAppDir=yes
DisableProgramGroupPage=yes
DisableReadyPage=no
PrivilegesRequired=lowest
; RWSM installs per user, never elevated: a folder reached through a junction the user made
; (RWSM on another drive) must work, so Inno's RedirectionGuard (error 448) stays off.
RedirectionGuard=no
; Not x64compatible: Windows on ARM can't run RWSM's macOS. Setup refuses there before it replaces anything.
ArchitecturesAllowed=x64os
ArchitecturesInstallIn64BitMode=x64os
OutputDir={#SourcePath}..\dist
OutputBaseFilename={#OutputName}
SetupIconFile={#SourcePath}..\assets\brand\rwsm.ico
UninstallDisplayIcon={app}\bin\RwsmManager.exe
Compression=lzma2/fast
SolidCompression=yes
WizardStyle=modern
; Do not let Restart Manager shut down a VM or restart an old daemon mid-upgrade.
CloseApplications=no
RestartApplications=no

[Files]
Source: "{#StageDir}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs

; Versions before the native window served it from ui\ and kept a browser cache. Older ones also controlled
; the VM with reims-ctl, and those up to 0.2.9 ran it with QEMU.
[InstallDelete]
Type: files; Name: "{app}\cache\cargo\bin\reims-ctl.exe"
Type: files; Name: "{app}\cache\cargo\bin\reims-util.exe"
Type: dirifempty; Name: "{app}\cache\cargo\bin"
Type: dirifempty; Name: "{app}\cache\cargo"
Type: filesandordirs; Name: "{app}\ui"
Type: filesandordirs; Name: "{app}\cache\webview2"
Type: filesandordirs; Name: "{app}\runtime\reims-ctl\qemu"
Type: filesandordirs; Name: "{app}\runtime\reims-ctl\prebuilt"
Type: filesandordirs; Name: "{app}\src\rwsm-guest\macos27"
Type: filesandordirs; Name: "{app}\licenses\qemu-patches"

#ifndef UpgradeSmokeTest
[Tasks]
Name: "desktopicon"; Description: "Create a desktop shortcut"; GroupDescription: "Additional shortcuts:"; Flags: unchecked
[Icons]
Name: "{autoprograms}\RWSM"; Filename: "{app}\bin\RwsmManager.exe"; WorkingDir: "{app}\bin"
Name: "{autodesktop}\RWSM"; Filename: "{app}\bin\RwsmManager.exe"; WorkingDir: "{app}\bin"; Tasks: desktopicon
[Run]
Filename: "{app}\bin\RwsmManager.exe"; Description: "Launch RWSM"; Flags: nowait postinstall skipifsilent unchecked
#endif

[Code]
var
  ConfirmedDirectory: String;
  RegisteredDirectory: String;

const
  GENERIC_READ_ACCESS = $80000000;
  FILE_SHARE_ALL = 7;
  OPEN_EXISTING_FILE = 3;
  FILE_FLAG_BACKUP_SEMANTICS = $02000000;
  INVALID_HANDLE = -1;

function CreateFileW(lpFileName: String; dwDesiredAccess, dwShareMode: Cardinal; lpSecurityAttributes: Cardinal;
  dwCreationDisposition, dwFlagsAndAttributes: Cardinal; hTemplateFile: THandle): THandle;
  external 'CreateFileW@kernel32.dll stdcall';
function GetFinalPathNameByHandleW(hFile: THandle; lpszFilePath: String; cchFilePath: Cardinal; dwFlags: Cardinal): Cardinal;
  external 'GetFinalPathNameByHandleW@kernel32.dll stdcall';
function CloseHandle(hObject: THandle): Boolean;
  external 'CloseHandle@kernel32.dll stdcall';

// The folder a path really is, through junctions and symbolic links (mklink /J moves RWSM to
// another drive); the path itself when it doesn't exist (yet).
function FinalPath(Path: String): String;
var
  H: THandle;
  Buf: String;
  N: Cardinal;
begin
  Result := Path;
  H := CreateFileW(Path, GENERIC_READ_ACCESS, FILE_SHARE_ALL, 0, OPEN_EXISTING_FILE, FILE_FLAG_BACKUP_SEMANTICS, 0);
  if H = THandle(INVALID_HANDLE) then exit;
  try
    SetLength(Buf, 1024);
    N := GetFinalPathNameByHandleW(H, Buf, 1024, 0);
    if (N > 0) and (N < 1024) then begin
      SetLength(Buf, N);
      if Copy(Buf, 1, 8) = '\\?\UNC\' then Buf := '\\' + Copy(Buf, 9, Length(Buf))
      else if Copy(Buf, 1, 4) = '\\?\' then Buf := Copy(Buf, 5, Length(Buf));
      Result := Buf;
    end;
  finally
    CloseHandle(H);
  end;
end;

function NormalPath(Path: String): String;
begin
  Result := Lowercase(RemoveBackslashUnlessRoot(FinalPath(ExpandFileName(Path))));
end;

function ExistingInstallation: Boolean;
begin
  Result := FileExists(ExpandConstant('{app}\bin\rwsmd.exe')) or
    FileExists(ExpandConstant('{app}\bin\RwsmManager.exe')) or
    ((RegisteredDirectory <> '') and
     (NormalPath(RegisteredDirectory) = NormalPath(ExpandConstant('{app}'))));
end;

procedure InitializeWizard;
var
  Key, Id: String;
begin
  Id := '{#AppIdValue}';
  StringChangeEx(Id, '{{', '{', True);
  Key := 'Software\Microsoft\Windows\CurrentVersion\Uninstall\' + Id + '_is1';
  if not RegQueryStringValue(HKCU, Key, 'Inno Setup: App Path', RegisteredDirectory) then
    RegQueryStringValue(HKLM, Key, 'Inno Setup: App Path', RegisteredDirectory);
end;

function NextButtonClick(CurPageID: Integer): Boolean;
begin
  Result := True;
  if CurPageID <> wpReady then exit;
  if (RegisteredDirectory <> '') and
     (NormalPath(RegisteredDirectory) <> NormalPath(ExpandConstant('{app}'))) then begin
    SuppressibleMsgBox('RWSM is already installed at ' + RegisteredDirectory + '.' + #13#10 +
      'Update that installation to keep using its macOS runtime and avoid running conflicting copies.',
      mbError, MB_OK, IDOK);
    Result := False;
    exit;
  end;
  if ExistingInstallation and (ConfirmedDirectory <> NormalPath(ExpandConstant('{app}'))) then begin
    if WizardSilent then
      Result := ExpandConstant('{param:UPGRADE|0}') = '1'
    else
      Result := MsgBox('An existing RWSM installation was found.' + #13#10#13#10 +
        'Update or repair it by replacing its program files?' + #13#10#13#10 +
        'Your macOS runtime, installed Mac apps, passwords and settings will be kept.' + #13#10 +
        'RWSM and its background service will close during the update. Stop the macOS runtime in RWSM Settings first.',
        mbConfirmation, MB_YESNO or MB_DEFBUTTON1) = IDYES;
    if Result then ConfirmedDirectory := NormalPath(ExpandConstant('{app}'));
  end;
end;

function FileInUse(const FileName: String): Boolean;
var
  Stream: TFileStream;
begin
  Result := False;
  if not FileExists(FileName) then exit;
  try
    Stream := TFileStream.Create(FileName, fmOpenReadWrite or fmShareDenyNone);
    Stream.Free;
  except
    Result := True;
  end;
end;

function CloseInstalledPrograms: Boolean;
var
  Locator, Services, Processes, Process: Variant;
  I, Code: Integer;
  FileName, TargetBin: String;
begin
  Result := False;
  TargetBin := NormalPath(ExpandConstant('{app}\bin')) + '\';
  try
    Locator := CreateOleObject('WbemScripting.SWbemLocator');
    Services := Locator.ConnectServer('', 'root\CIMV2');
    Processes := Services.ExecQuery('SELECT ExecutablePath, ProcessId FROM Win32_Process WHERE ' +
      'Name="rwsmd.exe" OR Name="RwsmManager.exe" OR Name="rwsm.exe" OR Name="rwsmlaunch.exe"');
    for I := 0 to Processes.Count - 1 do begin
      Process := Processes.ItemIndex(I);
      if not VarIsNull(Process.ExecutablePath) then begin
        FileName := NormalPath(Process.ExecutablePath);
        if (FileName = TargetBin + 'rwsmd.exe') or
           (FileName = TargetBin + 'rwsmmanager.exe') or
           (FileName = TargetBin + 'rwsm.exe') or
           (FileName = TargetBin + 'rwsmlaunch.exe') then begin
          Log('Closing this installation''s RWSM program: ' + FileName);
          Code := Process.Terminate(0);
          if Code <> 0 then exit;
        end;
      end;
    end;
    Result := True;
  except
    Log('Could not close RWSM programs automatically: ' + GetExceptionMessage);
  end;
end;

// RWSM 0.2.9 could build macOS 27, which only runs with the engine that this version no longer has.
function RunsMacOS27: Boolean;
var
  Saved: AnsiString;
  Text: String;
begin
  Result := False;
  if not LoadStringFromFile(ExpandConstant('{app}\runtime\config\macos27.json'), Saved) then exit;
  Text := String(Saved);
  StringChangeEx(Text, ' ', '', True);
  Result := Pos('"macos27":true', Text) > 0;
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  I: Integer;
begin
  Result := '';
  if not ExistingInstallation then exit;
  if ConfirmedDirectory <> NormalPath(ExpandConstant('{app}')) then begin
    Result := 'The update was not confirmed. Existing files have not been replaced.';
    exit;
  end;
  if RunsMacOS27 then begin
    Result := 'This Mac runs macOS 27, which this version of RWSM can''t run. Go back to macOS 26 in RWSM''s Settings > macOS first, or keep the version you have. Nothing has been replaced.';
    exit;
  end;
  if FileInUse(ExpandConstant('{app}\bin\rwsm-vm.exe')) or
     FileInUse(ExpandConstant('{app}\runtime\reims-ctl\qemu\current\bin\qemu-system-x86_64.exe')) or
     FileInUse(ExpandConstant('{app}\runtime\reims-ctl\qemu\current\bin\qemu-system-x86_64w.exe')) or
     FileInUse(ExpandConstant('{app}\runtime\reims-ctl\qemu\current\bin\qemu-img.exe')) or
     FileInUse(ExpandConstant('{app}\cache\cargo\bin\reims-ctl.exe')) or
     FileInUse(ExpandConstant('{app}\cache\cargo\bin\reims-util.exe')) then begin
    Result := 'The macOS runtime or its installation is still running. Save your Mac documents, stop macOS in RWSM Settings and close setup, then try again. Nothing has been replaced.';
    exit;
  end;
  if not CloseInstalledPrograms then begin
    Result := 'Close RWSM and its background service, then try again. Nothing has been replaced.';
    exit;
  end;
  for I := 0 to 19 do begin
    if not FileInUse(ExpandConstant('{app}\bin\rwsmd.exe')) and
       not FileInUse(ExpandConstant('{app}\bin\RwsmManager.exe')) and
       not FileInUse(ExpandConstant('{app}\bin\rwsm.exe')) and
       not FileInUse(ExpandConstant('{app}\bin\rwsmlaunch.exe')) then exit;
    Sleep(100);
  end;
  Result := 'RWSM is still closing. Please try again in a moment. Nothing has been replaced.';
end;

// ---------------------------------------------------------------- uninstall
// Inno removes the program files it installed. RWSM also leaves, per user: a startup entry, .dmg,
// .pkg and .app associations, a Start menu and Desktop shortcut for every Mac app, and the macOS
// runtime (tens of GB, possibly on another drive through runtime\config\storage-path.txt).
var
  DeleteRuntimeData: Boolean;

procedure StopRuntimeForUninstall;
var
  Code: Integer;
begin
  Exec(ExpandConstant('{app}\bin\rwsm.exe'), 'vm stop', '', SW_HIDE, ewWaitUntilTerminated, Code);
  CloseInstalledPrograms;
end;

function LinkTarget(const Lnk: String): String;
var
  Shell, Link: Variant;
begin
  Result := '';
  try
    Shell := CreateOleObject('WScript.Shell');
    Link := Shell.CreateShortcut(Lnk);
    Result := Link.TargetPath;
  except
  end;
end;

// Shortcuts that run one of this installation's programs (Mac apps run rwsmlaunch.exe, RWSM itself
// RwsmManager.exe, an old taskbar pin of a Mac window rwsmd.exe); other shortcuts stay.
function IsOurLink(const Lnk: String): Boolean;
var
  Target, Bin: String;
begin
  Target := NormalPath(LinkTarget(Lnk));
  Bin := NormalPath(ExpandConstant('{app}\bin'));
  Result := (Target = Bin + '\rwsmlaunch.exe') or (Target = Bin + '\rwsmmanager.exe') or
            (Target = Bin + '\rwsmd.exe') or (Target = Bin + '\rwsm.exe');
end;

procedure RemoveMacAppShortcuts(const Dir: String);
var
  F: TFindRec;
begin
  if FindFirst(AddBackslash(Dir) + '*.lnk', F) then begin
    try
      repeat
        if IsOurLink(AddBackslash(Dir) + F.Name) then
          DeleteFile(AddBackslash(Dir) + F.Name);
      until not FindNext(F);
    finally
      FindClose(F);
    end;
  end;
end;

// Taskbar pins live in per-app subfolders of ImplicitAppShortcuts as well.
procedure RemoveShortcutsBelow(const Dir: String);
var
  F: TFindRec;
begin
  RemoveMacAppShortcuts(Dir);
  if FindFirst(AddBackslash(Dir) + '*', F) then begin
    try
      repeat
        if (F.Attributes and FILE_ATTRIBUTE_DIRECTORY <> 0) and (F.Name <> '.') and (F.Name <> '..') then begin
          RemoveMacAppShortcuts(AddBackslash(Dir) + F.Name);
          RemoveDir(AddBackslash(Dir) + F.Name);
        end;
      until not FindNext(F);
    finally
      FindClose(F);
    end;
  end;
end;

// Files RWSM keeps outside its folder: per-account copies of the runtime's SSH key, the streamed
// frame and update downloads in %TEMP%, diagnostic report copies there.
procedure RemoveFilesOutsideApp;
var
  F: TFindRec;
  Temp: String;
begin
  DelTree(ExpandConstant('{localappdata}\RWSM\ssh'), True, True, True);
  DeleteFile(ExpandConstant('{localappdata}\RWSM\root.txt'));
  RemoveDir(ExpandConstant('{localappdata}\RWSM'));
  Temp := AddBackslash(GetEnv('TEMP'));
  if Temp = '\' then exit;
  DeleteFile(Temp + 'rwsm_stream_frame.ppm');
  DeleteFile(Temp + 'rwsm_stream_frame.ppm.tmp');
  DelTree(Temp + 'RWSM-Update', True, True, True);
  DelTree(Temp + 'RWSM-Update', True, True, True);
  if FindFirst(Temp + '*RWSM-diagnostics-*', F) then begin
    try
      repeat
        DeleteFile(Temp + F.Name);
      until not FindNext(F);
    finally
      FindClose(F);
    end;
  end;
end;

procedure RemoveAssociation(const Ext, ProgId: String);
var
  Current: String;
begin
  if RegQueryStringValue(HKCU, 'Software\Classes\' + Ext, '', Current) and (Current = ProgId) then
    RegDeleteKeyIncludingSubkeys(HKCU, 'Software\Classes\' + Ext);
  RegDeleteKeyIncludingSubkeys(HKCU, 'Software\Classes\' + ProgId);
end;

// A junction made by "Choose storage location": removing the link leaves its target alone.
procedure RemoveLink(const Path: String);
begin
  if DirExists(Path) then RemoveDir(Path);
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  StoragePath, RunValue: String;
  Lines: TArrayOfString;
begin
  if CurUninstallStep = usUninstall then begin
    DeleteRuntimeData := False;
    if not UninstallSilent and DirExists(ExpandConstant('{app}\runtime\reims-ctl')) then
      DeleteRuntimeData := MsgBox('Also delete the macOS runtime?' + #13#10#13#10 +
        'This removes macOS, the Mac apps installed in it, their documents and settings, and the downloaded ' +
        'macOS installer, and gives their disk space back to Windows. It can''t be undone.' + #13#10#13#10 +
        'Choose No to keep them for a later RWSM installation in the same folder.',
        mbConfirmation, MB_YESNO or MB_DEFBUTTON2) = IDYES;
    StopRuntimeForUninstall;
    RemoveMacAppShortcuts(ExpandConstant('{userprograms}'));
    RemoveMacAppShortcuts(ExpandConstant('{userprograms}\RWSM Apps'));
    RemoveDir(ExpandConstant('{userprograms}\RWSM Apps'));
    RemoveMacAppShortcuts(ExpandConstant('{userdesktop}'));
    RemoveShortcutsBelow(ExpandConstant('{userappdata}\Microsoft\Internet Explorer\Quick Launch\User Pinned\TaskBar'));
    RemoveShortcutsBelow(ExpandConstant('{userappdata}\Microsoft\Internet Explorer\Quick Launch\User Pinned\ImplicitAppShortcuts'));
    RemoveFilesOutsideApp;
    RemoveAssociation('.dmg', 'RWSM.MacDiskImage');
    RemoveAssociation('.pkg', 'RWSM.MacPackage');
    RemoveAssociation('.app', 'RWSM.MacAppBundle');
    if RegQueryStringValue(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Run', 'RWSM', RunValue) and
       (Pos(Lowercase(ExpandConstant('{app}')), Lowercase(RunValue)) > 0) then
      RegDeleteValue(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Run', 'RWSM');
    // The language chosen in RWSM's window.
    RegDeleteValue(HKCU, 'Software\RWSM', 'Language');
    RegDeleteKeyIfEmpty(HKCU, 'Software\RWSM');
  end;
  if CurUninstallStep = usPostUninstall then begin
    // Caches and logs are no one's data: they go even when the runtime stays.
    DelTree(ExpandConstant('{app}\cache\webview2'), True, True, True);
    DelTree(ExpandConstant('{app}\logs'), True, True, True);
    DelTree(ExpandConstant('{app}\bin'), True, True, True);
    RemoveDir(ExpandConstant('{app}'));
  end;
  if (CurUninstallStep = usPostUninstall) and DeleteRuntimeData then begin
    StoragePath := '';
    if LoadStringsFromFile(ExpandConstant('{app}\runtime\config\storage-path.txt'), Lines) and (GetArrayLength(Lines) > 0) then
      StoragePath := Trim(Lines[0]);
    RemoveLink(ExpandConstant('{app}\runtime\reims-ctl\vms'));
    RemoveLink(ExpandConstant('{app}\runtime\reims-ctl\installers'));
    RemoveLink(ExpandConstant('{app}\cache\tmp'));
    if StoragePath <> '' then begin
      DelTree(AddBackslash(StoragePath) + 'vms', True, True, True);
      DelTree(AddBackslash(StoragePath) + 'installers', True, True, True);
      DelTree(AddBackslash(StoragePath) + 'tmp', True, True, True);
      RemoveDir(StoragePath);
    end;
    DelTree(ExpandConstant('{app}\runtime'), True, True, True);
    DelTree(ExpandConstant('{app}\cache'), True, True, True);
    DelTree(ExpandConstant('{app}\logs'), True, True, True);
    RemoveDir(ExpandConstant('{app}'));
  end;
end;

function UpdateReadyMemo(Space, NewLine, MemoUserInfoInfo, MemoDirInfo, MemoTypeInfo,
  MemoComponentsInfo, MemoGroupInfo, MemoTasksInfo: String): String;
begin
  Result := MemoDirInfo;
  if ExistingInstallation then
    Result := 'Update/repair existing RWSM program files.' + NewLine +
      'Keep the macOS runtime, Mac apps and settings.' + NewLine + NewLine + Result;
  Result := Result + NewLine + MemoGroupInfo + NewLine + MemoTasksInfo;
end;
