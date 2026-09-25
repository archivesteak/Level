# Test fonts

`FamiljenGrotesk-Regular.ttf` and `FamiljenGrotesk-Medium.ttf` are Familjen Grotesk 2.002, copied unchanged from
HazardGrid (`iosApp/iosApp/Fonts/`, identical to `androidApp/src/main/res/font/`). `level-text` uses them in tests and
benchmarks because they exercise the cases the built-in Noto Sans does not:

- 1200 units per em (Noto Sans has 1000), with ascender 1230, descender −270, line gap 0, cap height 780 and x-height
  600;
- kerning only through GPOS (no `kern` table): in "AV" the A's advance drops from 735 to 685 units in Medium;
- `f_f`, `f_f_i` and `f_f_l` ligatures;
- overlapping contours in A, Q and 4;
- no precomposed ṭ, ḥ or ǎ, but the base letters and combining marks, so the shaper decomposes them;
- no Greek or Cyrillic, so those fall back to Noto Sans.

Licensed under the SIL Open Font License 1.1; see [`FamiljenGrotesk-OFL.txt`](FamiljenGrotesk-OFL.txt).
