{ Part of the [Code] of packaging\installer.iss, in a file of its own so that
  packaging\windows\test_code.py can run it in a registry of its own.

  Who makes the Explorer's thumbnails is written to the registry by the program alone
  (`thumbnails`, native\dfv_thumbs\src\keys.rs), and given back by it. Here is which of its
  words the setup gives it, and what the uninstaller does where it couldn't be asked. }

const
  Records = 'Software\DeepFieldViewer.Thumbnails';
  Classes = 'Software\Classes';
  OurClass = '{409607BC-907D-4FB2-89CB-37ADFFFEF8F7}';
  Maker = '\ShellEx\{e357fccd-a995-4576-b01f-234630154e96}';

{ The word for `thumbnails`. Was: the one of before, if any. Ticked says something only where somebody was
  shown the tick or gave it on the command line (Asked): a silent update has it from the last
  install, and it may have been switched in the program since. }
function Choice(Ticked, Asked: Boolean; Was: String): String;
begin
  if not Asked and ((Was = 'off') or (Was = 'missing') or (Was = 'all')) then Result := Was
  else if not Ticked then Result := 'off'
  else if Was = 'all' then Result := 'all'
  else Result := 'missing';
end;

{ A type or a program that still names us gets back what its record says. False: it couldn't be. }
function GivenBack(Root: Integer; Name: String): Boolean;
var
  Key, Old: String;
  Had: Cardinal;
begin
  Key := Classes + '\' + Name;
  if RegQueryDWordValue(Root, Records + '\' + Name, 'Had', Had) and (Had <> 0) and
     RegQueryStringValue(Root, Records + '\' + Name, 'Old', Old) then
    Result := RegWriteStringValue(Root, Key + Maker, '', Old)
  else begin
    Result := RegDeleteValue(Root, Key + Maker, '');
    RegDeleteKeyIfEmpty(Root, Key + Maker);
    RegDeleteKeyIfEmpty(Root, Key + '\ShellEx');
    RegDeleteKeyIfEmpty(Root, Key);
  end;
end;

{ After `thumbnails off`, which does this better but may not have run: the program is gone, or an
  older one that doesn't know the word, or another was switching. }
procedure GiveAllBack(Root: Integer);
var
  Names: TArrayOfString;
  Who: String;
  Around: Cardinal;
  I: Integer;
  Left: Boolean;
begin
  Left := False;
  if RegGetSubkeyNames(Root, Classes, Names) then
    for I := 0 to GetArrayLength(Names) - 1 do
      if RegQueryStringValue(Root, Classes + '\' + Names[I] + Maker, '', Who) and (CompareText(Who, OurClass) = 0) then
        if not GivenBack(Root, Names[I]) then Left := True;
  { (Whoever installs the program again still needs the records then.) }
  if Left then exit;
  RegDeleteKeyIncludingSubkeys(Root, Classes + '\CLSID\' + OurClass);
  RegDeleteKeyIncludingSubkeys(Root, Classes + '\Wow6432Node\CLSID\' + OurClass);
  if RegQueryDWordValue(Root, Records, 'Around', Around) then begin
    if Around and 4 <> 0 then RegDeleteKeyIfEmpty(Root, Classes + '\Wow6432Node\CLSID');
    if Around and 2 <> 0 then RegDeleteKeyIfEmpty(Root, Classes + '\Wow6432Node');
    if Around and 1 <> 0 then RegDeleteKeyIfEmpty(Root, Classes + '\CLSID');
  end;
  RegDeleteKeyIncludingSubkeys(Root, Records);
end;
