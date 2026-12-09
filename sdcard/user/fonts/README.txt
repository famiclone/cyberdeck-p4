Drop any .ttf or .otf font files into this folder (/sdcard/user/fonts/).
Recommended monospace fonts: JetBrainsMono, Iosevka, FiraCode, IBMPlexMono, Hack.

Then set in /sdcard/user/config.ini:
  font = YourFontFile.ttf
  # Optional weight for Variable TTF fonts (100..900 or light/regular/medium/semibold/bold):
  # font = YourVariableFont.ttf:500
  font_size = 12   # 7..14

Run 'reload' in LazyBox terminal to apply live across all apps.
Set 'font = default' to use the built-in ProFont.
