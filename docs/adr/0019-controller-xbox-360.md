# ADR 0019 — Controller degli ospiti sempre come Xbox 360

- Stato: accettato, da verificare su hardware (DualSense via cavo, host Windows)
- Data: 2026-12-28

## Contesto

Il DualSense collegato con il cavo al PC dell'ospite non era riconosciuto sull'host, mentre gli altri
controller funzionavano. Dalla 1.0.0-rc.9 Falco scriveva `gamepad = auto` nella configurazione di
Sunshine, al posto di `x360` previsto dalla specifica (§8.1).

Con `auto`, quando Moonlight dichiara un controller PlayStation, Sunshine crea tramite ViGEm un
DualShock 4 virtuale, che non passa da XInput. Molti giochi leggono solo XInput e non lo vedono, e
nemmeno le icone degli input di Falco, che usano XInput. La causa è ricavata dalla lettura dei
sorgenti, non ancora da una prova.

## Decisione

`gamepad = x360`: ogni controller degli ospiti arriva all'host come Xbox 360.

## Conseguenze

- Tutti i controller seguono la stessa strada, quella che già funziona.
- Si perdono giroscopio, touchpad e luci del DualSense; i giochi mostrano i simboli Xbox.
- Chi li vuole può rimettere `gamepad = auto` con `advanced.sunshine_overrides`.
- La modifica conta sull'**host**: serve la versione nuova sul PC che condivide.
