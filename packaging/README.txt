Amar Gram @VERSION@ - Portable Windows 11 (x64)
==================================================

Amar Gram is a native Windows 11 desktop app for sending a folder of files
to a Telegram group or channel you own. Files are sent as documents, one at a
time, in natural order, with pause/resume, automatic recovery from dropped
connections, and per-file progress.

QUICK START
-----------
1. Extract the entire zip to a folder you can write to, for example:
      %LOCALAPPDATA%\Programs\Amar-Gram
   You can run it from any folder, including a USB drive. Do not run it
   directly from inside the zip.
2. Double-click amar-gram.exe.
3. Create a Telegram API application at https://my.telegram.org/apps if you do
   not already have api_id and api_hash values.
4. Enter your api_id, api_hash, and phone number in the app, then complete the
   Telegram login (including your 2FA password if enabled).
5. Choose a destination, add files or a folder, and press Start.

REQUIREMENTS
------------
- 64-bit Windows 11 (x64)
- An internet connection
- Your own Telegram API credentials and a Telegram account

No installer or separate runtime is required. The Microsoft Visual C++ runtime
is linked statically, and the app has no WebView or bundled browser.

WHERE YOUR DATA IS STORED
-------------------------
Amar Gram stores its settings and Telegram session in:
    %APPDATA%\AmarGram
This folder is outside the extracted app folder. It is encrypted at rest with
Windows DPAPI for your Windows user account. Keep it private; signing out in
the app clears the cached session and queue. To redirect the profile directory
for testing, set the AMARGRAM_CONFIG_DIR environment variable to a local folder.

IMPORTANT
---------
- This is an unsigned build, so Windows SmartScreen may show a warning the
  first time you run it. Only run copies downloaded from the official release
  page: https://github.com/anujbigdata/Amar-Gram/releases
- Verify the zip with the published SHA-256 checksum before extracting.
- Never share your api_hash, Telegram login code, 2FA password, or the
  %APPDATA%\AmarGram folder.
- Uploads go only to Telegram's MTProto servers.

Verifying the checksum in PowerShell:
    Get-FileHash .\Amar-Gram-v@VERSION@-windows-x64-portable.zip -Algorithm SHA256
Compare the result with the .sha256 file on the release page.

LICENSE
-------
MIT License. See LICENSE in this folder.
Source code: https://github.com/anujbigdata/Amar-Gram
