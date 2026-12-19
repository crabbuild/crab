[Setup]
AppId=dev.crab.desktop
AppName=Crab
AppVersion={#Version}
DefaultDirName={localappdata}\Programs\Crab
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
Compression=lzma2
SolidCompression=yes
UninstallDisplayIcon={app}\Crab.exe

[Files]
Source: "{#Input}\*"; DestDir: "{app}"; Flags: recursesubdirs createallsubdirs ignoreversion

[Icons]
Name: "{userprograms}\Crab"; Filename: "{app}\Crab.exe"
