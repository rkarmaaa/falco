import { beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import type { CoreEvent } from '@/ipc';

// Core finto: risposte decise dal test ed eventi spediti a mano
const fake = vi.hoisted(() => ({
  listeners: [] as ((e: { method: string; params: unknown }) => void)[],
  calls: [] as string[],
  handlers: {} as Record<string, (p: unknown) => unknown>,
}));
vi.mock('@/ipc', async (original) => ({
  ...(await original<typeof import('@/ipc')>()),
  isTauri: () => false,
  getTransport: async () => ({ onEvent: (cb: (e: CoreEvent) => void) => fake.listeners.push(cb), onConnection: () => {} }),
  rpc: async (method: string, params?: unknown) => {
    fake.calls.push(method);
    return fake.handlers[method]?.(params) ?? {};
  },
}));

const emit = (method: string, params: unknown = {}) => fake.listeners.forEach((cb) => cb({ method, params }));
const snapshot = { host: { state: 'stopped' }, streaming: false, network: { tailscale: 'needsLogin' } };

beforeEach(() => {
  vi.resetModules();
  fake.listeners.length = 0;
  fake.calls.length = 0;
  fake.handlers = {
    'state.snapshot': () => structuredClone(snapshot),
    'config.get': () => ({ config: {} }),
    'friends.list': () => [],
    'invite.list': () => [],
    'host.guests': () => ({ guests: [] }),
    'host.pending': () => ({ knocks: [], requests: [], playInvites: [] }),
  };
});

describe('avvisi di chi bussa', () => {
  it('ritrova chi ha bussato a finestra chiusa, una volta sola, e lo toglie alla fine', async () => {
    const luca = { friendId: 'L', name: 'Luca' };
    fake.handlers['host.pending'] = () => ({ knocks: [luca], requests: [], playInvites: [] });
    const { initSocial, social } = await import('@/stores/social');
    await initSocial();
    emit('session.knock', luca);
    expect(social.knocks).toEqual([luca]);
    emit('session.knockEnded', { friendId: 'L' });
    expect(social.knocks).toEqual([]);
  });
});

describe('sessione', () => {
  it('le impostazioni cambiate mentre si bussa non annullano l\'ingresso', async () => {
    const { core, initCore, joinFriend } = await import('@/stores/core');
    await initCore();
    fake.handlers['session.join'] = () => new Promise(() => {});
    void joinFriend('L', 'Luca');
    fake.calls.length = 0;
    emit('config.changed', { key: 'stream.vsync', value: true });
    await flushPromises();
    expect(core.session.phase).toBe('starting');
    expect(fake.calls).toEqual(['config.get']);
  });

  it('un secondo «Entra» non cancella lo stream in corso', async () => {
    const { core, initCore, joinFriend } = await import('@/stores/core');
    await initCore();
    await joinFriend('L', 'Luca');
    emit('session.started', { host: 'h', friendId: 'L', name: 'Luca', pid: 1 });
    await expect(joinFriend('B', 'Bea')).rejects.toMatchObject({ data: { reason: 'already' } });
    expect(core.session.host).toBe('Luca');
  });

  it('un ingresso annullato non è un errore', async () => {
    const { attempt, errors } = await import('@/stores/errors');
    await attempt('x', () => Promise.reject({ code: -32004, message: 'annullato', data: { reason: 'cancelled' } }));
    expect(errors.toasts).toHaveLength(0);
    await attempt('x', () => Promise.reject({ code: -32004, message: 'no', data: { reason: 'full' } }));
    expect(errors.toasts).toHaveLength(1);
  });

  it('la rete collegata aggiorna lo stato in alto', async () => {
    const { core, initCore } = await import('@/stores/core');
    await initCore();
    fake.handlers['state.snapshot'] = () => ({ ...snapshot, network: { tailscale: 'running' } });
    emit('presence.changed', { self: { tailscale: true } });
    await flushPromises();
    expect(core.snapshot?.network.tailscale).toBe('running');
  });
});

describe('PermissionEditor', () => {
  it('aprire la scheda non riassegna un ruolo scaduto', async () => {
    fake.handlers['friend.getPermissions'] = () => ({ role: 'giocatore', overrides: {}, effective: { role: 'spettatore', gamepads: 0 }, paired: true });
    const { i18n } = await import('@/i18n');
    const { default: PermissionEditor } = await import('@/components/PermissionEditor.vue');
    mount(PermissionEditor, { props: { friendId: 'L' }, global: { plugins: [i18n] } });
    await flushPromises();
    expect(fake.calls).not.toContain('friend.setPermissions');
  });
});
