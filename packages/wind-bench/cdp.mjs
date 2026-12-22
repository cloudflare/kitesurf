// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

/** Connects to the engine, or to the inspector of workerd. `call` rejects when the other side
 * reports an error or closes the connection. @param {string} url
 * @returns {Promise<{call: (method: string, params?: object) => Promise<any>, events: object[],
 * close: () => void}>} */
export async function connect(url) {
  const socket = new WebSocket(url);
  await new Promise((done, fail) => {
    socket.onopen = done;
    socket.onerror = () => fail(new Error("cannot connect to " + url));
  });
  const pending = new Map();
  const events = [];
  let id = 0;
  let closed = false;
  socket.onmessage = ({ data }) => {
    const message = JSON.parse(data);
    if (!message.id) return void events.push(message);
    const { done, fail } = pending.get(message.id);
    pending.delete(message.id);
    if (message.error) fail(new Error(message.error.message));
    else done(message.result);
  };
  socket.onclose = () => {
    closed = true;
    for (const { fail } of pending.values()) fail(new Error("the connection closed"));
    pending.clear();
  };
  const call = (method, params = {}) =>
    new Promise((done, fail) => {
      if (closed) return void fail(new Error("the connection closed"));
      pending.set(++id, { done, fail });
      socket.send(JSON.stringify({ id, method, params }));
    });
  return { call, events, close: () => socket.close() };
}
