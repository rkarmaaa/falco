# ADR 0020 — Rete installata da sola, in background

- Stato: accettato. Su un Mac M1 installazione e collegamento alla rete Falco verificati; da provare uno stream e tutta la parte Windows
- Data: 2026-12-29

## Contesto

Richiesta di Marco: chi scarica Falco deve ritrovarsi la rete pronta, in background e non come
un'app in più. L'ADR 0012 installava il client ufficiale: su macOS significa un'app con icona nella
barra dei menu e un'estensione di sistema da approvare; su Windows un'icona nel tray a ogni accesso.

## Decisione

**macOS**: dentro Falco c'è `falco-net`, cioè `tailscaled` open source (BSD-3) con la CLI nello
stesso file, compilato da `scripts/build-falco-net.sh` a una versione fissata. Al primo uso Falco
chiede la password una volta e registra il LaunchDaemon `app.falco.net`. Usa l'interfaccia `utun`
del kernel: niente app, icona o estensione. Il file è copiato in
`/Library/Application Support/Falco/net`, modificabile solo da root, perché gira come root.

**Windows**: l'installer di Falco, già amministratore, scarica l'MSI ufficiale, ne verifica la firma
e lo installa senza aprire l'app (`TS_NOLAUNCH`), collegato anche senza app
(`TS_UNATTENDEDMODE=always`) e con gli aggiornamenti automatici. Poi toglie il collegamento
«Tailscale» dall'esecuzione automatica. L'MSI non si può includere: il client per Windows non è
tutto open source.

Un Tailscale già installato si riusa, non si tocca e ha la precedenza. Se la rete manca, Falco la
chiede da solo a finestra aperta, al massimo una volta per avvio.

## Conseguenze

- Falco per macOS cresce di circa 28 MB per architettura.
- Tailscale consiglia `tailscaled` su macOS solo a utenti esperti e lo dichiara meno provato. MagicDNS
  non funziona da solo: Falco usa gli indirizzi IP e non ne ha bisogno.
- Gli aggiornamenti di sicurezza di `falco-net` arrivano con Falco: va alzata la versione nello
  script. Quando cambia, la password si chiede di nuovo.
- Cancellare Falco non toglie il servizio. Per rimuoverlo:
  `sudo launchctl bootout system/app.falco.net; sudo rm -rf /Library/LaunchDaemons/app.falco.net.plist "/Library/Application Support/Falco/net"`
- Se il client per Windows si aggiorna da solo, potrebbe rimettere l'icona: da verificare.
