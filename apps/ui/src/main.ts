import { createApp } from 'vue';
import { i18n } from './i18n';
import './styles/main.scss';

// Stessa pagina per tre finestre: l'app, il pulsantino a schermo intero e le notifiche sopra lo
// stream. Ognuna carica solo il suo codice: le due piccole non tengono in memoria tutta l'app
const load = {
  '#pill': () => import('./PillApp.vue'),
  '#toasts': () => import('./ToastsApp.vue'),
}[location.hash] ?? (() => import('./App.vue'));
void load().then((m) => createApp(m.default).use(i18n).mount('#app'));
