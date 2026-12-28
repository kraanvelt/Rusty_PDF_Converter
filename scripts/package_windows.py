"""Package the standard portable build as one EXE and a per-user Windows MSI.

Run after build.ps1 on Windows x64 with Python 3.11+. The MSI uses only
Windows Installer standard actions. Build tools are not needed at runtime.
"""
import ctypes as ct
import hashlib
import os
import shutil
import subprocess
import tempfile
import tomllib
import uuid
import zipfile
from contextlib import contextmanager
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
DIST = ROOT / "dist"
NAME = "Rusty PDF Converter"
PROJECT = "https://github.com/kraanvelt/Rusty_PDF_Converter"
VERSION = tomllib.loads((ROOT / "Cargo.toml").read_text("utf-8"))["package"]["version"]
PREFIX = f"RustyPDFConverter-{VERSION}-windows-x64"

# Freeze these identities across later releases. ProductCode changes by version.
FAMILY = uuid.UUID("89dbe9a8-7676-438c-81a9-12621fa654d8")
FILES = {
    "Converter": ("RUSTYP~1.EXE", NAME + ".exe"),
    "Guide": ("README.TXT", "README.txt"),
    "Estonian": ("LOEMIND.TXT", "LOEMIND.txt"),
    "Usage": ("USAGE.TXT", "usage.txt"),
    "License": ("LICENSE", "LICENSE"),
    "Notices": ("THIRDP~1.TXT", "THIRD-PARTY-NOTICES.txt"),
}


def guid(key):
    value = uuid.uuid5(FAMILY, key) if key else FAMILY
    return "{" + str(value).upper() + "}"


# Use Unicode paths and close all Windows Installer handles before publishing.
msi = ct.WinDLL("msi.dll", winmode=0x800)
H = ct.c_uint32
W = ct.c_wchar_p


def check(status):
    if status:
        error = msi.MsiGetLastErrorRecord()
        message = ct.create_unicode_buffer(1024)
        if error:
            msi.MsiFormatRecordW(0, error, message, ct.byref(H(len(message))))
            msi.MsiCloseHandle(error)
        raise OSError(status, "Windows Installer: " + message.value)


@contextmanager
def handle():
    value = H()
    try:
        yield value
    finally:
        if value.value:
            msi.MsiCloseHandle(value)


def execute(db, sql, row=()):
    with handle() as view, handle() as record:
        check(msi.MsiDatabaseOpenViewW(db, W(sql), ct.byref(view)))
        if row:
            record.value = msi.MsiCreateRecord(len(row))
            if not record.value:
                raise MemoryError("Cannot allocate MSI record")
            for i, item in enumerate(row, 1):
                if isinstance(item, Path):
                    check(msi.MsiRecordSetStreamW(record, i, W(str(item))))
                elif isinstance(item, int):
                    check(msi.MsiRecordSetInteger(record, i, item))
                elif item is not None:
                    check(msi.MsiRecordSetStringW(record, i, W(item)))
        check(msi.MsiViewExecute(view, record))
        check(msi.MsiViewClose(view))


def table(db, name, spec, keys, rows):
    cols = [item.strip().split(" ", 1) for item in spec.split(",")]
    fields = ", ".join(f"`{k}` {t}" for k, t in cols)
    pk = ", ".join(f"`{k}`" for k in keys.split())
    execute(db, f"CREATE TABLE `{name}` ({fields} PRIMARY KEY {pk})")
    params = ", ".join("?" for _ in cols)
    names = ", ".join(f"`{k}`" for k, _ in cols)
    for row in rows:
        if len(row) != len(cols):
            raise ValueError(f"Invalid {name} row")
        execute(db, f"INSERT INTO `{name}` ({names}) VALUES ({params})", row)


def summary(db):
    with handle() as info:
        check(msi.MsiGetSummaryInformationW(db, None, 16, ct.byref(info)))
        fields = {
            2: "Installation Database", 3: NAME, 4: "Kraanvelt",
            5: "PDF, Windows", 6: f"{NAME} {VERSION} for the current user",
            7: "x64;1033", 9: "{" + str(uuid.uuid4()).upper() + "}",
            18: "Rusty PDF Converter packaging",
        }
        for key, text in fields.items():
            check(msi.MsiSummaryInfoSetPropertyW(info, key, 30, 0, None, W(text)))
        # Windows Installer 5, compressed cabinet, no elevated privileges.
        for key, kind, number in [(1, 2, 1252), (14, 3, 500), (15, 3, 10), (19, 3, 2)]:
            check(msi.MsiSummaryInfoSetPropertyW(info, key, kind, number, None, None))
        check(msi.MsiSummaryInfoPersist(info))


def install_tables(db, stage):
    table(db, "Property", "Property CHAR(72) NOT NULL, Value LONGCHAR NOT NULL LOCALIZABLE",
          "Property", [
              ("ProductName", NAME), ("ProductVersion", VERSION),
              ("ProductLanguage", "1033"), ("Manufacturer", "Kraanvelt"),
              ("ProductCode", guid("product/" + VERSION)), ("UpgradeCode", guid(None)),
              ("ARPPRODUCTICON", "app.ico"), ("ARPNOMODIFY", "1"),
              ("ARPURLINFOABOUT", PROJECT), ("ARPHELPLINK", PROJECT + "/issues"),
              ("SecureCustomProperties", "OLDVERSION;NEWVERSION"),
          ])
    table(db, "Directory",
          "Directory CHAR(72) NOT NULL, Directory_Parent CHAR(72), DefaultDir CHAR(255) NOT NULL LOCALIZABLE",
          "Directory", [
              ("TARGETDIR", None, "SourceDir"),
              ("LocalAppDataFolder", "TARGETDIR", "."),
              ("Programs", "LocalAppDataFolder", "Programs"),
              ("INSTALLDIR", "Programs", "RUSTYP~1|" + NAME),
              ("ProgramMenuFolder", "TARGETDIR", "."),
          ])
    # Own only the files from the clean ZIP and the per-user Start menu link.
    # Stable HKCU component key paths keep repair and removal user-specific.
    components = ["Program", "Menu"]
    table(db, "Component",
          "Component CHAR(72) NOT NULL, ComponentId CHAR(38), Directory_ CHAR(72) NOT NULL, "
          "Attributes SHORT NOT NULL, Condition CHAR(255), KeyPath CHAR(72)",
          "Component", [
              ("Program", guid("files"), "INSTALLDIR", 260, None, "InstallPath"),
              ("Menu", guid("shortcut"), "ProgramMenuFolder", 260, None, "MenuVersion"),
          ])
    key = r"Software\RustyPDFConverter\Installer"
    table(db, "Registry",
          "Registry CHAR(72) NOT NULL, Root SHORT NOT NULL, Key CHAR(255) NOT NULL LOCALIZABLE, "
          "Name CHAR(255) LOCALIZABLE, Value LONGCHAR LOCALIZABLE, Component_ CHAR(72) NOT NULL",
          "Registry", [
              ("InstallPath", 1, key, "Path", "[INSTALLDIR]", "Program"),
              ("MenuVersion", 1, key, "Version", VERSION, "Menu"),
          ])
    rows = []
    for seq, (file_id, (short, name)) in enumerate(FILES.items(), 1):
        msi_name = name if name.upper() == short else short + "|" + name
        version = VERSION + ".0" if file_id == "Converter" else "Converter"
        rows.append((file_id, "Program", msi_name, (stage / file_id).stat().st_size,
                     version, None, 512, seq))
    table(db, "File",
          "File CHAR(72) NOT NULL, Component_ CHAR(72) NOT NULL, FileName CHAR(255) NOT NULL LOCALIZABLE, "
          "FileSize LONG NOT NULL, Version CHAR(72), Language CHAR(20), Attributes SHORT, Sequence SHORT NOT NULL",
          "File", rows)
    table(db, "Shortcut",
          "Shortcut CHAR(72) NOT NULL, Directory_ CHAR(72) NOT NULL, Name CHAR(128) NOT NULL LOCALIZABLE, "
          "Component_ CHAR(72) NOT NULL, Target CHAR(72) NOT NULL, Arguments CHAR(255), "
          "Description CHAR(255) LOCALIZABLE, Hotkey SHORT, Icon_ CHAR(72), IconIndex SHORT, "
          "ShowCmd SHORT, WkDir CHAR(72)", "Shortcut", [
              ("OpenConverter", "ProgramMenuFolder", "RUSTYP~1|" + NAME, "Menu",
               "[#Converter]", None, "Read, convert and merge PDFs", None, None, None, 1, "INSTALLDIR"),
          ])
    table(db, "RemoveFile",
          "FileKey CHAR(72) NOT NULL, Component_ CHAR(72) NOT NULL, FileName CHAR(255) LOCALIZABLE, "
          "DirProperty CHAR(72) NOT NULL, InstallMode SHORT NOT NULL",
          "FileKey", [("EmptyFolder", "Program", None, "INSTALLDIR", 2)])
    table(db, "Feature",
          "Feature CHAR(38) NOT NULL, Feature_Parent CHAR(38), Title CHAR(64) LOCALIZABLE, "
          "Description CHAR(255) LOCALIZABLE, Display SHORT, Level SHORT NOT NULL, "
          "Directory_ CHAR(72), Attributes SHORT NOT NULL",
          "Feature", [("Main", None, NAME, None, 1, 1, "INSTALLDIR", 0)])
    table(db, "FeatureComponents", "Feature_ CHAR(38) NOT NULL, Component_ CHAR(72) NOT NULL",
          "Feature_ Component_", [("Main", component) for component in components])
    table(db, "Media",
          "DiskId SHORT NOT NULL, LastSequence SHORT NOT NULL, DiskPrompt CHAR(64) LOCALIZABLE, "
          "Cabinet CHAR(255), VolumeLabel CHAR(32), Source CHAR(72)",
          "DiskId", [(1, len(FILES), None, "#payload.cab", None, None)])
    table(db, "Icon", "Name CHAR(72) NOT NULL, Data OBJECT NOT NULL", "Name",
          [("app.ico", ROOT / "resources/app.ico")])
    execute(db, "INSERT INTO `_Streams` (`Name`, `Data`) VALUES (?, ?)", ("payload.cab", stage / "payload.cab"))


def actions(db):
    # Find only other versions. Keep same-version maintenance in MSI's hands.
    table(db, "Upgrade",
          "UpgradeCode CHAR(38) NOT NULL, VersionMin CHAR(20), VersionMax CHAR(20), "
          "Language CHAR(255), Attributes LONG NOT NULL, Remove CHAR(255), ActionProperty CHAR(72) NOT NULL",
          "UpgradeCode VersionMin VersionMax Language Attributes", [
              (guid(None), "0.0.0", VERSION, None, 256, None, "OLDVERSION"),
              (guid(None), VERSION, None, None, 2, None, "NEWVERSION"),
          ])
    table(db, "LaunchCondition", "Condition CHAR(255) NOT NULL, Description CHAR(255) NOT NULL LOCALIZABLE",
          "Condition", [
              ("Installed OR NOT NEWVERSION", "A newer version is already installed."),
              ("Installed OR VersionNT64", "This build requires 64-bit Windows."),
          ])
    spec = "Action CHAR(72) NOT NULL, Condition CHAR(255), Sequence SHORT"
    preparation = [
        ("FindRelatedProducts", None, 25), ("LaunchConditions", None, 100),
        ("CostInitialize", None, 800), ("FileCost", None, 900), ("CostFinalize", None, 1000),
        ("MigrateFeatureStates", None, 1200),
    ]
    table(db, "InstallExecuteSequence", spec, "Action", preparation + [
        ("InstallValidate", None, 1400), ("InstallInitialize", None, 1500),
        ("RemoveExistingProducts", "OLDVERSION", 1510), ("ProcessComponents", None, 1600),
        ("UnpublishFeatures", None, 1800), ("RemoveRegistryValues", None, 2600),
        ("RemoveShortcuts", None, 3200), ("RemoveFiles", None, 3500),
        ("InstallFiles", None, 4000), ("CreateShortcuts", None, 4500),
        ("WriteRegistryValues", None, 5000), ("RegisterUser", None, 6000),
        ("RegisterProduct", None, 6100), ("PublishFeatures", None, 6300),
        ("PublishProduct", None, 6400), ("InstallFinalize", None, 6600),
    ])
    table(db, "AdminExecuteSequence", spec, "Action", preparation[2:5] + [
        ("InstallValidate", None, 1400), ("InstallInitialize", None, 1500),
        ("InstallAdminPackage", None, 3900), ("InstallFiles", None, 4000),
        ("InstallFinalize", None, 6600),
    ])


def package():
    archive = DIST / (PREFIX + ".zip")
    portable = DIST / (PREFIX + "-portable.exe")
    installer = DIST / (PREFIX + "-setup.msi")
    # Never distribute a locally installed app folder. Only accept the six
    # standard package members generated by build.ps1 without optional DLLs.
    with tempfile.TemporaryDirectory(dir=ROOT / "target") as tmp:
        stage = Path(tmp)
        with zipfile.ZipFile(archive) as z:
            if sorted(z.namelist()) != sorted(NAME + "/" + name for _, name in FILES.values()):
                raise ValueError("Unexpected ZIP contents. Run the standard build first.")
            for file_id, (_, name) in FILES.items():
                data = z.read(NAME + "/" + name)
                if data != (DIST / NAME / name).read_bytes():
                    raise ValueError(f"ZIP and executable folder disagree on {name}")
                (stage / file_id).write_bytes(data)
        directives = [
            ".OPTION EXPLICIT", ".Set Cabinet=ON", ".Set Compress=ON",
            ".Set CompressionType=LZX", ".Set CompressionMemory=21",
            ".Set CabinetNameTemplate=payload.cab", ".Set DiskDirectory1=.",
            ".Set MaxDiskSize=0", ".Set MaxCabinetSize=0", *FILES,
        ]
        (stage / "files.ddf").write_text("\n".join(directives) + "\n", encoding="ascii")
        makecab = Path(os.environ["SystemRoot"]) / "System32/makecab.exe"
        subprocess.run([makecab, "/F", "files.ddf"], cwd=stage, check=True, stdout=subprocess.DEVNULL)
        output = stage / installer.name
        with handle() as db:
            check(msi.MsiOpenDatabaseW(W(str(output)), ct.c_void_p(3), ct.byref(db)))
            install_tables(db, stage)
            actions(db)
            summary(db)
            check(msi.MsiDatabaseCommit(db))
        shutil.copyfile(stage / "Converter", portable)
        output.replace(installer)
    lines = []
    for path in [portable, installer, archive]:
        digest = hashlib.sha256(path.read_bytes()).hexdigest()
        lines.append(f"{digest}  {path.name}\n")
        print(path.name, path.stat().st_size, digest)
    (DIST / "SHA256SUMS.txt").write_text("".join(lines), encoding="ascii", newline="\n")


if __name__ == "__main__":
    package()
