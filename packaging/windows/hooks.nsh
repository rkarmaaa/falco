; Hook dell'installer NSIS di Falco (Tauri 2, bundle.windows.nsis.installerHooks).
; Regole firewall limitate alla tailnet (§9), chiusura dei processi prima di aggiornare.

!macro FALCO_KILL
  nsExec::Exec 'taskkill /F /T /IM falco-core.exe'
  nsExec::Exec 'taskkill /F /T /IM falco-ui.exe'
  ; /T chiude anche il Sunshine avviato dal core, senza toccare altri Sunshine del sistema
!macroend

; I motori si reinstallano da zero: così un aggiornamento toglie anche i file che il pacchetto non
; contiene più (ADR 0021). Qui non c'è nulla dell'utente: i dati stanno in %LOCALAPPDATA%\Falco.
!macro FALCO_CLEAN_ENGINES
  RMDir /r "$INSTDIR\engines"
!macroend

; L'installer del driver serve solo durante l'installazione. Windows mostra il peso senza.
!macro FALCO_DROP_VIGEM
  RMDir /r "$INSTDIR\engines\vigembus"
  ${GetSize} "$INSTDIR" "/S=0K" $0 $1 $2
  WriteRegDWORD SHCTX "${UNINSTKEY}" "EstimatedSize" "$0"
!macroend

!macro NSIS_HOOK_PREINSTALL
  !insertmacro FALCO_KILL
  ; Un attimo perché Windows rilasci i file dei processi appena chiusi
  Sleep 500
  !insertmacro FALCO_CLEAN_ENGINES
!macroend

!macro NSIS_HOOK_POSTINSTALL
  ; Sunshine crea all'avvio la cartella config accanto al proprio .exe. Il core gira come utente
  ; normale e non può scrivere in Program Files: la crea l'installer (basta che esista, i dati
  ; veri stanno in %LOCALAPPDATA%\Falco)
  CreateDirectory "$INSTDIR\engines\sunshine\config"
  ; Controller degli ospiti: driver ViGEmBus in silenzio, solo se il servizio non c'è già.
  ; Stessa conferma di Windows dell'installer di Falco, nessuna finestra in più.
  ClearErrors
  ReadRegStr $0 HKLM "SYSTEM\CurrentControlSet\Services\ViGEmBus" "ImagePath"
  IfErrors 0 falco_vigem_done
  IfFileExists "$INSTDIR\engines\vigembus\ViGEmBus-setup.exe" 0 falco_vigem_done
  ExecWait '"$INSTDIR\engines\vigembus\ViGEmBus-setup.exe" /exenoui /qn /norestart'
  falco_vigem_done:
  !insertmacro FALCO_DROP_VIGEM
  ; Rete (ADR 0020): client Tailscale ufficiale, senza la sua icona. Lo scarica e lo verifica il
  ; core. Se non riesce (niente Internet) Falco ci riprova da solo al primo avvio. Non durante gli
  ; aggiornamenti automatici: chi l'ha tolto non se lo ritrova.
  IfSilent falco_net_done
  ClearErrors
  ReadRegStr $0 HKLM "SYSTEM\CurrentControlSet\Services\Tailscale" "ImagePath"
  IfErrors 0 falco_net_done
  DetailPrint "Preparo la rete sicura (circa 170 MB)..."
  nsExec::Exec '"$INSTDIR\falco-core.exe" --install-network'
  Pop $0
  falco_net_done:
  ; Streaming in ingresso solo dagli intervalli di Tailscale (100.64.0.0/10, fd7a:115c:a1e0::/48)
  nsExec::Exec 'netsh advfirewall firewall delete rule name="Falco Sunshine"'
  nsExec::Exec 'netsh advfirewall firewall add rule name="Falco Sunshine" dir=in action=allow program="$INSTDIR\engines\sunshine\sunshine.exe" remoteip=100.64.0.0/10,fd7a:115c:a1e0::/48 enable=yes'
  nsExec::Exec 'netsh advfirewall firewall delete rule name="Falco Presence"'
  nsExec::Exec 'netsh advfirewall firewall add rule name="Falco Presence" dir=in action=allow program="$INSTDIR\falco-core.exe" remoteip=100.64.0.0/10,fd7a:115c:a1e0::/48 enable=yes'
  ; Avvio con il sistema solo per utente (HKCU) e solo se attivato nelle impostazioni: via le
  ; voci HKLM lasciate da versioni precedenti, che l'app non può più togliere da sola
  DeleteRegValue HKLM "Software\Microsoft\Windows\CurrentVersion\Run" "Falco"
  ; Avvio del core nel tray: allinea l'avvio con il sistema alle impostazioni e registra falco://.
  ; Come utente normale, non con i privilegi dell'installer: un core da amministratore
  ; crea una pipe che la finestra di Falco (utente normale) non può aprire (EPERM).
  nsis_tauri_utils::RunAsUser "$INSTDIR\falco-core.exe" "--autostart"
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  !insertmacro FALCO_KILL
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  nsExec::Exec 'netsh advfirewall firewall delete rule name="Falco Sunshine"'
  nsExec::Exec 'netsh advfirewall firewall delete rule name="Falco Presence"'
  RMDir "$INSTDIR\engines\sunshine\config"
  DeleteRegKey HKCU "Software\Classes\falco"
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "Falco"
  DeleteRegValue HKLM "Software\Microsoft\Windows\CurrentVersion\Run" "Falco"
!macroend
