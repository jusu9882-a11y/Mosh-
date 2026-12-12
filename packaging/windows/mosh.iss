#define MyAppName "Mosh"
#define MyAppVersion "0.1.0"
#define MyAppPublisher "JUSU TECH TEAM"

[Setup]
AppId={{A94B5E20-3F64-4A4C-9E21-12D0A4C9A001}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppPublisher={#MyAppPublisher}
DefaultDirName={autopf}\Mosh
DefaultGroupName=Mosh
DisableProgramGroupPage=yes
OutputDir=dist
OutputBaseFilename=Mosh-Setup-x64
ArchitecturesAllowed=x64
ArchitecturesInstallIn64BitMode=x64
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
UninstallDisplayIcon={app}\mosh.exe
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
SetupLogging=yes

[Files]
Source: "..\..\compiler\target\release\mosh.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\README.md"; DestDir: "{app}"; DestName: "README.txt"; Flags: ignoreversion

[Icons]
Name: "{group}\Mosh REPL"; Filename: "{app}\mosh.exe"
Name: "{group}\Mosh Documentation"; Filename: "{app}\README.txt"
Name: "{group}\Uninstall Mosh"; Filename: "{uninstallexe}"

[Code]
function PathContainsEntry(const PathValue, Entry: string): Boolean;
var
  Parts: TStringList;
  I: Integer;
begin
  Result := False;
  Parts := TStringList.Create;
  try
    ExtractStrings([';'], [], PChar(PathValue), Parts);
    for I := 0 to Parts.Count - 1 do
      if CompareText(Trim(Parts[I]), Entry) = 0 then
      begin
        Result := True;
        Exit;
      end;
  finally
    Parts.Free;
  end;
end;

procedure AddMoshToUserPath;
var
  PathValue, InstallPath: string;
begin
  InstallPath := ExpandConstant('{app}');
  if not RegQueryStringValue(HKCU, 'Environment', 'Path', PathValue) then
    PathValue := '';
  if not PathContainsEntry(PathValue, InstallPath) then
  begin
    if (PathValue <> '') and (PathValue[Length(PathValue)] <> ';') then
      PathValue := PathValue + ';';
    PathValue := PathValue + InstallPath;
    RegWriteStringValue(HKCU, 'Environment', 'Path', PathValue);
  end;
end;

procedure RemoveMoshFromUserPath;
var
  PathValue, InstallPath, NewPath: string;
  Parts: TStringList;
  I: Integer;
begin
  InstallPath := ExpandConstant('{app}');
  if not RegQueryStringValue(HKCU, 'Environment', 'Path', PathValue) then
    Exit;
  Parts := TStringList.Create;
  try
    ExtractStrings([';'], [], PChar(PathValue), Parts);
    NewPath := '';
    for I := 0 to Parts.Count - 1 do
      if (Trim(Parts[I]) <> '') and (CompareText(Trim(Parts[I]), InstallPath) <> 0) then
      begin
        if NewPath <> '' then
          NewPath := NewPath + ';';
        NewPath := NewPath + Trim(Parts[I]);
      end;
    RegWriteStringValue(HKCU, 'Environment', 'Path', NewPath);
  finally
    Parts.Free;
  end;
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssPostInstall then
    AddMoshToUserPath;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usUninstall then
    RemoveMoshFromUserPath;
end;
