; 息看 安装程序：安装时引导配置息屏快捷键、看屏端口与关键开关
; 编译：ISCC.exe xikan-setup.iss

#define MyAppName "息看"
#define MyAppVersion "4.6.5"

[Setup]
AppId={{9C2A7E64-4F1B-4C8D-9A62-3B5E7D1F0A21}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppVerName={#MyAppName} {#MyAppVersion}
AppPublisher={#MyAppName}
DefaultDirName={localappdata}\Programs\Xikan
DefaultGroupName={#MyAppName}
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
OutputDir=dist
OutputBaseFilename=息看安装程序-v{#MyAppVersion}
SetupIconFile=assets\xikan.ico
UninstallDisplayIcon={app}\xikan.exe
UninstallDisplayName={#MyAppName}
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
ShowLanguageDialog=no
VersionInfoVersion={#MyAppVersion}.0
VersionInfoDescription={#MyAppName} 安装程序
VersionInfoProductName={#MyAppName}
VersionInfoProductVersion={#MyAppVersion}

[Languages]
Name: "zh"; MessagesFile: "ChineseSimplified.isl"

[Tasks]
Name: "desktopicon"; Description: "创建桌面快捷方式（双击打开设置）"; GroupDescription: "附加任务："; Flags: checkedonce
Name: "autostart"; Description: "开机自动启动，后台常驻右下角"; GroupDescription: "附加任务："; Flags: checkedonce

[Files]
Source: "target\release\xikan.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "assets\xikan.ico"; DestDir: "{app}\assets"; Flags: ignoreversion
Source: "使用说明.txt"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#MyAppName}"; Filename: "{app}\xikan.exe"; Parameters: "--settings"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\xikan.exe"; Parameters: "--settings"; Tasks: desktopicon

[Registry]
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; \
    ValueName: "Xikan"; ValueData: """{app}\xikan.exe"""; Tasks: autostart; Flags: uninsdeletevalue

[Run]
Filename: "{app}\xikan.exe"; Parameters: "--vdd-align"; StatusMsg: "正在让虚拟屏缩放与主屏一致..."; \
    Flags: runhidden waituntilterminated
Filename: "{app}\xikan.exe"; Parameters: "--settings"; Description: "立即打开息看设置"; \
    Flags: nowait postinstall skipifsilent

[Code]
var
  CfgPage: TWizardPage;
  CbUsePrev: TNewCheckBox;
  LblPrevHint, LblKey, LblPort, LblHint: TNewStaticText;
  EdKey, EdPort: TNewEdit;
  CbLogin, CbRemote, CbPhys: TNewCheckBox;
  HasPrevCfg: Boolean;
  TasksAutoDone: Boolean;

function ExistingConfigPath: String;
var
  P1, P2: String;
begin
  Result := '';
  P1 := ExpandConstant('{localappdata}\Xikan\config.json');
  if FileExists(P1) then
  begin
    Result := P1;
    Exit;
  end;
  P2 := ExpandConstant('{app}\config.json');
  if FileExists(P2) then
    Result := P2;
end;

procedure ApplyPrevMode;
var
  En: Boolean;
begin
  En := not (HasPrevCfg and CbUsePrev.Checked);
  EdKey.Enabled := En;
  EdPort.Enabled := En;
  CbLogin.Enabled := En;
  CbRemote.Enabled := En;
  CbPhys.Enabled := En;
  if not HasPrevCfg then
    LblPrevHint.Caption := ''
  else if CbUsePrev.Checked then
    LblPrevHint.Caption := '已自动选中：本次只更新程序文件，原有配置原样保留。'
  else
    LblPrevHint.Caption := '已取消沿用：保存时会先备份旧配置，再按下面填写的内容写入。';
end;

procedure CbUsePrevClick(Sender: TObject);
begin
  ApplyPrevMode;
end;

procedure RefreshPrev;
begin
  HasPrevCfg := ExistingConfigPath <> '';
  CbUsePrev.Visible := HasPrevCfg;
  LblPrevHint.Visible := HasPrevCfg;
  if HasPrevCfg then
    CbUsePrev.Checked := True;
  ApplyPrevMode;
end;

procedure InitializeWizard;
begin
  CfgPage := CreateCustomPage(wpSelectDir, '基础功能配置',
    '安装过程中先把常用项配好，装完后随时可以在「息看 设置」里修改。');

  CbUsePrev := TNewCheckBox.Create(CfgPage);
  CbUsePrev.Parent := CfgPage.Surface;
  CbUsePrev.Left := 0;
  CbUsePrev.Top := 4;
  CbUsePrev.Width := CfgPage.SurfaceWidth;
  CbUsePrev.Caption := '一键沿用之前的配置（推荐，已安装过的不会改动原有设置）';
  CbUsePrev.Checked := False;
  CbUsePrev.OnClick := @CbUsePrevClick;

  LblPrevHint := TNewStaticText.Create(CfgPage);
  LblPrevHint.Parent := CfgPage.Surface;
  LblPrevHint.Left := 0;
  LblPrevHint.Top := 26;
  LblPrevHint.Caption := '';
  LblPrevHint.Font.Color := clGray;

  LblKey := TNewStaticText.Create(CfgPage);
  LblKey.Parent := CfgPage.Surface;
  LblKey.Caption := '息屏快捷键';
  LblKey.Top := 54;

  EdKey := TNewEdit.Create(CfgPage);
  EdKey.Parent := CfgPage.Surface;
  EdKey.Left := 0;
  EdKey.Top := 74;
  EdKey.Width := 200;
  EdKey.Text := 'Ctrl+Alt+Q';

  LblHint := TNewStaticText.Create(CfgPage);
  LblHint.Parent := CfgPage.Surface;
  LblHint.Left := 0;
  LblHint.Top := 100;
  LblHint.Caption := '格式：修饰键+主键，至少含一个修饰键，例如 Ctrl+Alt+Q';
  LblHint.Font.Color := clGray;

  LblPort := TNewStaticText.Create(CfgPage);
  LblPort.Parent := CfgPage.Surface;
  LblPort.Left := 0;
  LblPort.Top := 126;
  LblPort.Caption := '看屏服务端口（1024-65535）';

  EdPort := TNewEdit.Create(CfgPage);
  EdPort.Parent := CfgPage.Surface;
  EdPort.Left := 0;
  EdPort.Top := 146;
  EdPort.Width := 120;
  EdPort.Text := '9000';

  CbLogin := TNewCheckBox.Create(CfgPage);
  CbLogin.Parent := CfgPage.Surface;
  CbLogin.Left := 0;
  CbLogin.Top := 178;
  CbLogin.Width := CfgPage.SurfaceWidth;
  CbLogin.Caption := '点亮屏幕后需要输入登录密码（不勾选时直接回到桌面）';
  CbLogin.Checked := False;

  CbRemote := TNewCheckBox.Create(CfgPage);
  CbRemote.Parent := CfgPage.Surface;
  CbRemote.Left := 0;
  CbRemote.Top := 202;
  CbRemote.Width := CfgPage.SurfaceWidth;
  CbRemote.Caption := '允许在手机网页端手动开启键鼠控制（勾选后网页里可随时开关）';
  CbRemote.Checked := True;

  CbPhys := TNewCheckBox.Create(CfgPage);
  CbPhys.Parent := CfgPage.Surface;
  CbPhys.Left := 0;
  CbPhys.Top := 226;
  CbPhys.Width := CfgPage.SurfaceWidth;
  CbPhys.Caption := '允许鼠标、电源键、开盖等方式唤醒（不勾选时只有键盘能唤醒）';
  CbPhys.Checked := False;

  // 静默安装不会进配置页，须在此就判定是否已有配置，否则会按默认值重写旧配置
  RefreshPrev;
end;

/// 已装过的机器：附加任务按现状自动勾选，避免升级时把桌面快捷方式和开机自启清掉
procedure ApplyTasksIfInstalled;
var
  I: Integer;
  S: String;
begin
  if TasksAutoDone then Exit;
  TasksAutoDone := True;
  if ExistingConfigPath = '' then Exit;
  for I := 0 to WizardForm.TasksList.Items.Count - 1 do
  begin
    S := WizardForm.TasksList.Items[I];
    if Pos('创建桌面快捷方式', S) = 1 then
      WizardForm.TasksList.Checked[I] := FileExists(ExpandConstant('{autodesktop}\{#MyAppName}.lnk'))
    else if Pos('开机自动启动', S) = 1 then
      WizardForm.TasksList.Checked[I] := RegKeyExists(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Run');
  end;
end;

procedure CurPageChanged(CurPageID: Integer);
begin
  if CurPageID = CfgPage.ID then
    RefreshPrev;
  if CurPageID = wpSelectTasks then
    ApplyTasksIfInstalled;
end;

function IsValidHotkey(S: String): Boolean;
var
  I, Pluses: Integer;
  Last: String;
begin
  S := Trim(S);
  Result := False;
  Pluses := 0;
  for I := 1 to Length(S) do
    if S[I] = '+' then Pluses := Pluses + 1;
  if Pluses < 1 then Exit;

  Last := S;
  I := Length(S);
  while (I > 0) and (Last[I] <> '+') do Dec(I);
  Last := Trim(Copy(S, I + 1, Length(S)));
  if Last = '' then Exit;
  if (Pos('CTRL', Uppercase(S)) = 0) and (Pos('ALT', Uppercase(S)) = 0) and
     (Pos('SHIFT', Uppercase(S)) = 0) and (Pos('WIN', Uppercase(S)) = 0) then Exit;
  Result := True;
end;

function NextButtonClick(CurPageID: Integer): Boolean;
var
  Port: Integer;
begin
  Result := True;
  if CurPageID <> CfgPage.ID then Exit;
  if HasPrevCfg and CbUsePrev.Checked then Exit;

  if not IsValidHotkey(EdKey.Text) then
  begin
    MsgBox('快捷键格式不对：需要一个修饰键（Ctrl/Alt/Shift/Win）加一个主键，例如 Ctrl+Alt+Q。', mbError, MB_OK);
    Result := False;
    Exit;
  end;
  Port := StrToIntDef(Trim(EdPort.Text), 0);
  if (Port < 1024) or (Port > 65535) then
  begin
    MsgBox('端口要填 1024 到 65535 之间的数字，建议保持 9000。', mbError, MB_OK);
    Result := False;
  end;
end;

function HotkeyBool(S, Name: String): String;
begin
  if Pos(Name, Uppercase(S)) > 0 then Result := 'true' else Result := 'false';
end;

function HotkeyKey(S: String): String;
var
  I: Integer;
  Last: String;
begin
  Last := Trim(S);
  I := Length(Last);
  while (I > 0) and (Last[I] <> '+') do Dec(I);
  Last := Uppercase(Trim(Copy(Last, I + 1, Length(Last))));
  Result := Last;
end;

function BStr(b: Boolean): String;
begin
  if b then Result := 'true' else Result := 'false';
end;

procedure WriteConfig;
var
  Dir, Path, Json, Key, Hotkey, Bak: String;
  Port: Integer;
begin
  Dir := ExpandConstant('{localappdata}\Xikan');
  ForceDirectories(Dir);
  Path := Dir + '\config.json';

  if HasPrevCfg and CbUsePrev.Checked then
  begin
    Log('沿用原有配置，不改动：' + Path);
    Exit;
  end;

  if FileExists(Path) then
  begin
    Bak := Path + '.bak-' + GetDateTimeString('yyyymmddhh', #0, #0);
    if RenameFile(Path, Bak) then
      Log('旧配置已备份：' + Bak)
    else if CopyFile(Path, Bak, False) then
      Log('旧配置已复制备份：' + Bak)
    else
      Log('旧配置备份失败，继续覆盖：' + Path);
  end;

  Hotkey := Trim(EdKey.Text);
  Key := HotkeyKey(Hotkey);
  Port := StrToIntDef(Trim(EdPort.Text), 9000);
  if (Port < 1024) or (Port > 65535) then Port := 9000;

  Json := '{' + #13#10 +
    '  "autostart": ' + BStr(WizardIsTaskSelected('autostart')) + ',' + #13#10 +
    '  "open_settings_on_launch": true,' + #13#10 +
    '  "port": ' + IntToStr(Port) + ',' + #13#10 +
    '  "quality": 1,' + #13#10 +
    '  "allow_remote_input": ' + BStr(CbRemote.Checked) + ',' + #13#10 +
    '  "hotkey": {' + #13#10 +
    '    "ctrl": ' + HotkeyBool(Hotkey, 'CTRL') + ',' + #13#10 +
    '    "alt": ' + HotkeyBool(Hotkey, 'ALT') + ',' + #13#10 +
    '    "shift": ' + HotkeyBool(Hotkey, 'SHIFT') + ',' + #13#10 +
    '    "win": ' + HotkeyBool(Hotkey, 'WIN') + ',' + #13#10 +
    '    "key": "' + Key + '"' + #13#10 +
    '  },' + #13#10 +
    '  "allow_physical_wake": ' + BStr(CbPhys.Checked) + ',' + #13#10 +
    '  "require_login_on_wake": ' + BStr(CbLogin.Checked) + ',' + #13#10 +
    '  "shadow_logoff": true' + #13#10 +
    '}';
  SaveStringToFile(Path + '.tmp', Json, False);
  if not RenameFile(Path + '.tmp', Path) then
    Log('配置写入失败：' + Path);
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssPostInstall then
    WriteConfig;
end;

[End of file.]