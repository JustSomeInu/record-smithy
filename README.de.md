# Record Smithy

**Bildschirm, Fenster oder Bereich aufnehmen, als MP4 oder GIF.** Für macOS, Windows und Linux, auf Deutsch und Englisch.

[English](README.md) · Deutsch

![Record Smithy](assets/screenshot.webp)

## Was die App kann

- Nimmt einen ganzen Monitor, ein einzelnes Fenster oder einen gezogenen Bereich auf, mit 30 oder 60 Bildern pro Sekunde.
- Macht **Screenshots** derselben Quelle, mit Pfeilen, Rahmen, Text und verdeckten Stellen, als PNG oder JPEG.
- **Text kopieren** holt die Wörter aus einem Screenshot, bereit zum Einfügen. Beim ersten Mal wird die Texterkennung geladen (10 MB).
- Nimmt Mikrofon und Systemton auf, auf Wunsch nur den Ton einer einzigen App.
- Danach: Enden kürzen, Stücke aus der Mitte schneiden, Ausschnitt wählen, Tempo ändern, mit Vorschau.
- **Clip kopieren** legt die fertige Datei in die Zwischenablage, bereit für einen Chat.
- Erweitert: Mausklicks zeigen, Kamera einblenden, Tastenkürzel, Stellen verdecken, Pfeile, Rahmen und Text im Clip.

## Download

Die Datei für das eigene System steht unter [Neueste Version](https://github.com/JustSomeInu/record-smithy/releases/latest). Alles Nötige ist enthalten.

| System | Datei |
| --- | --- |
| macOS (Apple-Chip) | `Record-Smithy_<Version>_aarch64.dmg` |
| Windows (64 Bit) | `Record-Smithy_<Version>_x64-setup.exe` |
| Linux (64 Bit) | `Record-Smithy_<Version>_amd64.AppImage` |

Der [Smithy Hub](https://github.com/JustSomeInu/smithy-hub/releases/latest) installiert und aktualisiert alle Smithy-Apps an einem Ort.

Zum Prüfen eines Downloads `SHA256SUMS.txt` von derselben Seite daneben legen und
`sha256sum -c --ignore-missing SHA256SUMS.txt` ausführen (macOS: `shasum -a 256 -c --ignore-missing SHA256SUMS.txt`).
Unter Windows das Ergebnis von `Get-FileHash <Datei>` in PowerShell mit der Liste vergleichen.

### Erster Start

Die Apps sind nicht mit einem bezahlten Zertifikat signiert, deshalb warnen macOS und Windows einmal.

- **macOS:** Die App öffnen und die Warnung schließen. Dann unter **Systemeinstellungen → Datenschutz & Sicherheit**
  bis zum Hinweis auf Record Smithy blättern und **Dennoch öffnen** wählen.
- **Windows:** Erscheint SmartScreen, **Weitere Informationen** und dann **Trotzdem ausführen** wählen.
- **Linux:** Die `.AppImage` ausführbar machen (Dateieigenschaften oder `chmod +x`) und starten.

Auf macOS außerdem Record Smithy unter **Systemeinstellungen → Datenschutz & Sicherheit → Bildschirm- &
Systemaudioaufnahme** erlauben. Nach **Mikrofon** und **Kamera** fragt das System beim ersten Einschalten.

### Aktualisieren

Die neue Version über die alte installieren: die neue `-setup.exe` ausführen, die App in den Programmen ersetzen oder
die `.AppImage` austauschen. Einstellungen bleiben erhalten.

## So geht es

1. **Monitor**, **Fenster** oder **Bereich** wählen.
2. **Mikrofon** und **Systemton** einschalten, wenn der Clip Ton braucht.
3. **Aufnehmen** drücken, dann **Stopp**.
4. Bei Bedarf Enden kürzen, Ausschnitt oder Tempo ändern, dann speichern.
5. **Clip kopieren** legt die Datei in die Zwischenablage.

## Einstellungen erklärt

### Immer sichtbar

| Einstellung | Bedeutung |
| --- | --- |
| Monitor, Fenster, Bereich | Was aufgenommen wird: ein ganzer Bildschirm, ein Fenster oder ein gezogener Bereich. |
| Mikrofon, Eingang | Nimmt das Mikrofon auf und legt fest, welches. Der Balken zeigt die Lautstärke. |
| Systemton | Nimmt auf, was der Computer abspielt: alles oder nur eine App. |
| Format | **MP4** für normale Videos mit Ton. **GIF** für kurze Schleifen: ohne Ton, höchstens 1280 Pixel breit und 30 Bilder pro Sekunde. |
| Bildrate | **30** reicht meistens. **60** ist flüssiger für Spiele und ergibt größere Dateien. |
| Qualität | **Standard** passt fast immer. **Hoch** hält schnelle Bewegung scharf und braucht etwa doppelt so viel Platz. |
| Vorlauf | Wartet nach Aufnehmen oder Screenshot 3, 5 oder 10 Sekunden. Anfangs aus. |

### Nach der Aufnahme

| Einstellung | Bedeutung |
| --- | --- |
| Start, Ende | Schneidet an beiden Enden weg, was nicht gebraucht wird. |
| Stück ausschneiden | Entfernt etwas aus der Mitte. **Wiederherstellen** holt es zurück. |
| Ausschnitt | Behält nur einen Teil des Bildes, durch Ziehen oder mit Zahlen. |
| Tempo | Von halbem Tempo (0,5x) bis viermal so schnell (4x). Die Tonhöhe bleibt normal. |
| Verdecken (Erweitert) | **Unscharf** oder **Schwarz** über einer Stelle, für den ganzen Clip. |
| Pfeil, Rahmen, Text (Erweitert) | Farbe, Größe und ob sie im **ganzen Clip** oder **von bis** zu sehen sind. |

### Erweitert

| Einstellung | Bedeutung |
| --- | --- |
| Mausklicks | Zeichnet in der Aufnahme einen Ring um jeden Klick. |
| Kamera | Zeigt eine Webcam in einer Ecke nach Wahl, in Größe S, M oder L. |
| Tastenkürzel | Tasten für Start und Stopp, Pause und Screenshot, die auch in anderen Apps gehen. Ein Klick auf eine Taste ändert sie. |
| Wenn fertig | Nach dem Speichern einen Ton abspielen, den Ordner öffnen oder den Computer in den Ruhezustand versetzen. |
| Neue Versionen | Fragt GitHub einmal pro Start, ob es eine neuere Version gibt. Anfangs an. |

## Gut zu wissen

- **Ton einer App:** braucht PipeWire unter Linux, Windows 10 ab Version 2004 oder macOS ab 13. Apps erscheinen, sobald sie Ton abgespielt haben (unter macOS jede App mit einem Fenster).
- **Wayland (Linux):** Mausklicks lassen sich dort nicht zeigen, und das Fenster geht bei Screenshots nicht von selbst aus dem Weg. Mit einem **Vorlauf** lässt es sich vorher verkleinern. Tastenkürzel muss der Desktop unterstützen.
- **Tastenkürzel:** Anfangs `Strg+Alt+R` für Start und Stopp, `Strg+Alt+P` für Pause und `Strg+Alt+S` für Screenshots. Solange sie aus sind, ist nichts belegt.
- **Kamera:** Sie ist nur während der Aufnahme an. Fehlt sie, läuft die Aufnahme ohne sie weiter.
- **Senden an:** Eine gespeicherte MP4 öffnet mit einem Klick in Cut Smithy oder Shrink Smithy, ein Screenshot in Image Smithy oder PDF Smithy, wenn diese installiert sind und schon einmal geöffnet wurden.
- **Sprache:** Oben rechts: Englisch, Deutsch oder **Automatisch** nach dem System.

## Datenschutz

Aufnahmen bleiben auf dem Computer, nichts wird hochgeladen. Auch **Text kopieren** liest das Bild auf dem Computer;
nur die Texterkennung selbst wird einmal geladen, beim ersten Klick. Einmal pro Start fragt die App GitHub nach einer neuen
Version. Das lässt sich abschalten, und nichts wird von selbst installiert. **Fehlerbericht kopieren** legt die
Einzelheiten eines Fehlers in die Zwischenablage; gesendet wird nichts.

## Lizenz

Copyright © 2026 JustSomeInu. Freie Software unter der [GNU General Public License](LICENSE), Version 3 oder neuer,
ohne jede Gewährleistung. Hinweise für Entwickler und zu enthaltenen Teilen anderer stehen in der [englischen Fassung](README.md).
