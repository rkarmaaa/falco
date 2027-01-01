# Contratto IPC core ↔ UI

JSON-RPC 2.0, un messaggio JSON per riga, su named pipe `\\.\pipe\falco-core-<utente>` (Windows) o socket Unix `core.sock` nella cartella dati locale (macOS). Decisione: [ADR 0002](adr/0002-ipc-json-rpc.md). Tipi Rust in [`crates/falco-proto/src/ipc.rs`](../crates/falco-proto/src/ipc.rs), tipi TypeScript in [`apps/ui/src/ipc/types.ts`](../apps/ui/src/ipc/types.ts).

```json
→ {"jsonrpc":"2.0","id":1,"method":"host.setAvailable","params":{"available":true}}
← {"jsonrpc":"2.0","id":1,"result":{"available":true}}
← {"jsonrpc":"2.0","method":"presence.changed","params":{"self":{"hostAvailable":true}}}
```

## Metodi

| Metodo | Parametri | Risultato | Stato |
| --- | --- | --- | --- |
| `state.snapshot` | — | `StateSnapshot`: versione, milestone, stato, host disponibile, streaming, rete, numero di amici; `update` con la versione nuova già trovata | M0 |
| `config.get` | — | `{ config }` con tutte le sezioni del §15 | M0 |
| `config.set` | `{ key: "sezione.chiave", value }` | `{ applyAt: "now" \| "nextSession" \| "hostRestart" }` | M0 |
| `config.reset` | `{ section }` | `null` | M0 |
| `host.setAvailable` | `{ available }` | `{ available }`; avvia o ferma Sunshine, avanzamento con `host.state` | M1 |
| `net.runDoctor` | — | `{ checks: [{ id, level, value, action }] }`: Tailscale, UDP/NAT, percorso, porte, banda, jitter, postazione | M5 |
| `net.lanPeers` | — | Falco visti in LAN `[{ id, name, ip, port }]` | M5 |
| `net.loginHeadscale` | — | `{ url }`; avvia `tailscale login --login-server` e apre nel browser il link di accesso | M5 |
| `config.schema` | — | chiavi con tipo, opzioni, intervalli, `applyAt` | M5 |
| `config.export` | — | `{ text }` | M5 |
| `config.import` | `{ text }` | `null` (validato prima di salvare) | M5 |
| `app.openUi` | — | `null`; usato dalla seconda istanza del core | M0 |
| `host.pairings` | — | richieste di pairing in attesa `[{ id, name, address }]` | M1 |
| `host.approvePairing` | `{ id, pin, name }` | `null` | M1 |
| `host.clients` | — | dispositivi associati `[{ uuid, name, enabled }]` | M1 |
| `host.unpair` | `{ uuid }` | `null` | M1 |
| `host.setClientEnabled` | `{ uuid, enabled }` | `null` | M1 |
| `host.endSession` | — | `null` | M1 |
| `session.pair` | `{ host, port? }` | `{ pin, host }`; esito con l'evento `pair.result` | M1 |
| `session.join` | `{ host, port?, app? }` oppure `{ friendId }` | `null`; la UI resta aperta e incorpora lo stream ([ADR 0015](adr/0015-stream-incorporato-e-input-per-dispositivo.md)); stato con `session.started`, `session.stats`, `session.ended` | M1 |
| `session.leave` | — | `null`; chiude lo stream in corso (`session.ended` con `reason: "left"`) o annulla l'ingresso: `session.join` risponde allora con `reason: "cancelled"` | M7 |
| `host.recommend` | — | `{ profile, reasons, checks }`: profilo di condivisione consigliato dal Dottore di rete | M7 |
| `host.applyInputs` | — | `null`; riavvia subito la condivisione per applicare i dispositivi concessi | M7 |
| `profile.get` | — | `{ exists, id, tag, accent, name, avatarUrl }`; `{ exists: false, waiting: true }` se il portachiavi aspetta la password (poi `presence.changed` con `self.hasProfile`) | M2 |
| `profile.create` | `{ name }` | `null` | M2 |
| `profile.update` | `{ name?, status?, avatarBase64?, clearAvatar? }` | `null` | M2 |
| `friends.list` | — | amici con stato live, dispositivi e ruolo | M2 |
| `friends.refresh` | — | `null`; aggiorna subito la presenza | M2 |
| `friend.favorite` | `{ id, favorite }` | `null` | M2 |
| `friend.remove`, `friend.block` | `{ id }` | `null` | M2 |
| `invite.create` | `{ role, validityHours, uses }` | `{ link, expiresAt, tailscaleShared }` | M3 |
| `invite.list` | — | inviti con usi, scadenza, stato | M3 |
| `invite.revoke` | `{ tokenHash }` | `null` | M3 |
| `invite.preview` | `{ link }` | host, ruolo, permessi, scadenza | M3 |
| `invite.accept` | `{ link }` | `null`; avanzamento con `invite.progress` | M3 |
| `invite.approve` | `{ requestId, accept }` | `null` | M3 |
| `tailscale.setOAuth` | `{ clientId, clientSecret }` | `null` (verifica e salva nel portachiavi) | M3 |
| `friend.setPermissions` | — | — | M4 |
| `friend.getPermissions` | `{ id }` | `{ role, overrides, effective, paired }` | M4 |
| `friend.setPermissions` | `{ id, role?, overrides? }` | `null`; applicato subito in Sunshine | M4 |
| `friend.notify` | `{ id }` | `null`; «ti invito a giocare» | M4 |
| `host.answerKnock` | `{ friendId, accept }` | `null` | M4 |
| `host.kick` | `{ id }` | `null` | M4 |
| `host.guests` | — | `{ guests: [{ friendId, name, since }] }` | M4 |
| `host.pending` | — | `{ knocks: [{ friendId, name }], requests: [{ requestId, name, tag }], playInvites: [{ friendId, name }] }`: arrivati a finestra chiusa; gli inviti a giocare si consegnano una volta e scadono dopo 10 minuti | M7 |
| `update.check` | — | `{ available: { version, notes } \| null, current, enabled }` | M6 ([ADR 0008](adr/0008-aggiornamenti-automatici.md)) |
| `update.install` | — | `null`; scarica, verifica la firma, installa e riavvia | M6 |
| `tailscale.install` | — | `null`; pacchetto ufficiale con firma verificata, una conferma di sistema | M6 ([ADR 0012](adr/0012-nessuna-installazione-manuale.md)) |
| `app.openLink` | `{ link }` | `null`; apre «Accetta invito» (link `falco://` dal sistema) | M6 |

## Eventi

| Evento | Parametri | Stato |
| --- | --- | --- |
| `presence.changed` | `{ self: { status?, hostAvailable?, tailscale? } }` (`tailscale: true` = rileggere lo snapshot); in M2 anche gli amici | M0 |
| `config.changed` | `{ key, value }` oppure `{ section }` | M0 |
| `invite.progress` | `{ side: guest \| host, step, ok, message? }` | M3 |
| `invite.request` | `{ requestId, name, tag }` | M3 |
| `invite.requestEnded` | `{ requestId }`: risposta data o tempo scaduto | M7 |
| `host.state` | `{ state: stopped \| starting \| ready \| error, message? }` | M1 |
| `pair.result` | `{ host, ok }` | M1 |
| `session.stats` | `{ phase: connecting \| connected \| stats, rttMs?, fps?, bitrateKbps?, path? }` | M1 |
| `session.started` | `{ host, friendId, name, pid, startedAt, permissions, app }` | M7 |
| `session.ended` | `{ host, reason, durationS, stats?, latencyMs? }` | M1 |
| `host.input` | `{ keyboard, mouse, controller }`: dispositivi che stanno ricevendo input dagli ospiti | M7 |
| `error.occurred` | `{ source, message, data? }` | M7 |
| `session.knock` | `{ friendId, name }` | M4 |
| `session.knockEnded` | `{ friendId }`: risposta data, tempo scaduto o richiesta ritirata | M7 |
| `host.guests` | `{ guests }` | M4 |
| `play.invite` | `{ friendId, name }` | M4 |
| `ui.navigate` | `{ section }` | M4 |
| `net.warning` | — | M5 |
| `update.available` | `{ version, notes }` | M6 |
| `update.progress` | `{ step }` | M6 |
| `ui.openLink` | `{ link }` | M6 |
| `app.quit` | — : il core si sta chiudendo da «Esci», la finestra si chiude con lui | M6 |

## Codici di errore

| Codice | Significato | `data` |
| --- | --- | --- |
| `-32700` | JSON non valido | — |
| `-32601` | Metodo sconosciuto | — |
| `-32602` | Parametri non validi | — |
| `-32603` | Errore interno | — |
| `-32001` | Previsto dalla specifica, non ancora implementato | `{ milestone }` |
| `-32002` | Valore di configurazione non valido | `{ key, value, allowed, line }` |
| `-32003` | L'host non è attivo | — |
| `-32004` | Sessione non avviata | `{ reason }`: `not-hosting`, `no-access`, `schedule`, `full`, `no-answer`, `declined`, `unknown`, `offline` |
| `-32099` | Solo lato UI: core non raggiungibile | — |

## Prova da riga di comando

Con il core avviato:

```bash
node scripts/ipc-smoke.mjs
```
