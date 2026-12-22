// Steam Showcase Uploader — Open-Source Steam CM WebSocket Bridge
// Runs strictly inside https://steamcommunity.com/chat/ to reuse the user's
// already-authenticated Steam WebSocket CM session (no password or token export).
(function () {
  if (window.__ssuBridge && window.__ssuBridge.version === 1) {
    return 'ok';
  }

  const encoder = new TextEncoder();
  const decoder = new TextDecoder();

  const concatBytes = (...parts) => {
    const total = parts.reduce((acc, p) => acc + p.length, 0);
    const out = new Uint8Array(total);
    let offset = 0;
    for (const part of parts) {
      out.set(part, offset);
      offset += part.length;
    }
    return out;
  };

  const encodeVarint = (value) => {
    let n = BigInt(value);
    if (n < 0n || n > 0xffffffffffffffffn) {
      throw new Error('Invalid uint64 varint');
    }
    const out = [];
    do {
      const byte = Number(n & 0x7fn);
      n >>= 7n;
      out.push(byte | (n ? 0x80 : 0));
    } while (n);
    return Uint8Array.from(out);
  };

  const encodeField = (fieldNumber, wireType, value) => {
    let payload;
    if (wireType === 0) {
      payload = encodeVarint(value);
    } else if (wireType === 1) {
      payload = new Uint8Array(8);
      new DataView(payload.buffer).setBigUint64(0, BigInt(value), true);
    } else if (wireType === 2) {
      const raw = typeof value === 'string' ? encoder.encode(value) : value;
      payload = concatBytes(encodeVarint(raw.length), raw);
    } else {
      throw new Error('Unsupported protobuf wire type: ' + wireType);
    }
    return concatBytes(encodeVarint(fieldNumber * 8 + wireType), payload);
  };

  const encodeMessage = (fields) =>
    concatBytes(...fields.map(([id, wire, val]) => encodeField(id, wire, val)));

  const decodeMessage = (bytes) => {
    let offset = 0;
    const fields = {};

    const readVarint = () => {
      let n = 0n;
      for (let shift = 0n; shift < 70n; shift += 7n) {
        if (offset >= bytes.length) throw new Error('Truncated varint');
        const b = bytes[offset++];
        n |= BigInt(b & 0x7f) << shift;
        if (!(b & 0x80)) return n;
      }
      throw new Error('Oversized varint');
    };

    while (offset < bytes.length) {
      const tag = Number(readVarint());
      const id = tag >>> 3;
      const wire = tag & 7;
      if (!id) throw new Error('Invalid protobuf tag');

      let val;
      if (wire === 0) {
        val = readVarint();
      } else if (wire === 1 || wire === 5) {
        const len = wire === 1 ? 8 : 4;
        if (offset + len > bytes.length) throw new Error('Truncated fixed field');
        const view = new DataView(bytes.buffer, bytes.byteOffset + offset, len);
        val = wire === 1 ? view.getBigUint64(0, true) : BigInt(view.getUint32(0, true));
        offset += len;
      } else if (wire === 2) {
        const len = Number(readVarint());
        if (len > bytes.length - offset) throw new Error('Truncated length-delimited field');
        val = bytes.slice(offset, offset + len);
        offset += len;
      } else {
        throw new Error('Unsupported wire type: ' + wire);
      }
      (fields[id] ||= []).push(val);
    }
    return fields;
  };

  const pendingJobs = new Map();
  let jobSeq = crypto.getRandomValues(new BigUint64Array(1))[0] & 0x7fffffffffffffffn;
  let boundSocket = null;

  const getCmInterface = () => {
    const cm = window.g_FriendsUIApp && window.g_FriendsUIApp.m_CMInterface;
    if (!cm) throw new Error('Steam chat app is not ready yet');
    if (!cm.BIsConnected()) throw new Error('Steam CM WebSocket is not connected');
    return cm;
  };

  const handlePacket = async (bytes, depth = 0) => {
    if (depth > 8 || bytes.length < 8 || bytes.length > 8 * 1024 * 1024) return;
    const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    const emsg = view.getUint32(0, true) & 0x7fffffff;
    const headerLen = view.getUint32(4, true);
    if (headerLen > bytes.length - 8) return;

    const header = decodeMessage(bytes.slice(8, 8 + headerLen));
    const body = bytes.slice(8 + headerLen);

    // EMsg.Multi (1) — unwrap nested (possibly gzip-compressed) messages
    if (emsg === 1) {
      const multi = decodeMessage(body);
      let raw = multi[2] && multi[2][0];
      if (!raw) return;
      if (multi[1] && multi[1][0]) {
        if (multi[1][0] > 8n * 1024n * 1024n) throw new Error('Multi payload too large');
        const stream = new Blob([raw]).stream().pipeThrough(new DecompressionStream('gzip'));
        raw = new Uint8Array(await new Response(stream).arrayBuffer());
      }
      let pos = 0;
      while (pos + 4 <= raw.length) {
        const chunkLen = new DataView(raw.buffer, raw.byteOffset + pos, 4).getUint32(0, true);
        pos += 4;
        if (!chunkLen || pos + chunkLen > raw.length) throw new Error('Malformed Multi frame');
        await handlePacket(raw.slice(pos, pos + chunkLen), depth + 1);
        pos += chunkLen;
      }
      return;
    }

    const jobId = header[11] && header[11][0] ? header[11][0].toString() : null;
    const entry = jobId && pendingJobs.get(jobId);
    if (!entry) return;

    pendingJobs.delete(jobId);
    clearTimeout(entry.timer);
    try {
      const eresult = Number(header[13] && header[13][0] !== undefined ? header[13][0] : 0n);
      entry.resolve({ emsg, result: eresult, fields: decodeMessage(body) });
    } catch (err) {
      entry.reject(err);
    }
  };

  const onMessage = (ev) => {
    Promise.resolve(ev.data instanceof Blob ? ev.data.arrayBuffer() : ev.data)
      .then((buf) => handlePacket(new Uint8Array(buf)))
      .catch(() => {});
  };

  const onClose = () => {
    for (const entry of pendingJobs.values()) {
      clearTimeout(entry.timer);
      entry.reject(new Error('Steam CM connection closed'));
    }
    pendingJobs.clear();
  };

  const ensureSocketBound = () => {
    const cm = getCmInterface();
    if (boundSocket === cm.m_Socket) return cm;
    if (boundSocket) {
      try { boundSocket.removeEventListener('message', onMessage); } catch (_) {}
      try { boundSocket.removeEventListener('close', onClose); } catch (_) {}
    }
    boundSocket = cm.m_Socket;
    boundSocket.addEventListener('message', onMessage);
    boundSocket.addEventListener('close', onClose);
    return cm;
  };

  const sendServiceCall = (emsg, fields, methodName, timeoutMs) =>
    new Promise((resolve, reject) => {
      let cm;
      try {
        cm = ensureSocketBound();
      } catch (err) {
        return reject(err);
      }
      const socket = cm.m_Socket;
      if (!socket || socket.readyState !== 1) {
        return reject(new Error('Steam CM WebSocket is not open'));
      }

      const jobId = (++jobSeq).toString();
      const headerFields = [
        [1, 1, cm.m_steamid.ConvertTo64BitString()],
        [2, 0, BigInt.asUintN(64, BigInt(cm.m_Session.m_nSessionID))],
        [10, 1, jobId],
      ];
      if (methodName) {
        headerFields.push([12, 2, methodName]);
      }

      const headerBytes = encodeMessage(headerFields);
      const bodyBytes = encodeMessage(fields);
      const prefix = new Uint8Array(8);
      const view = new DataView(prefix.buffer);
      view.setUint32(0, (emsg | 0x80000000) >>> 0, true);
      view.setUint32(4, headerBytes.length, true);

      const ms = timeoutMs || 45000;
      const timer = setTimeout(() => {
        pendingJobs.delete(jobId);
        reject(new Error('Steam CM request timed out'));
      }, ms);

      pendingJobs.set(jobId, { resolve, reject, timer });
      try {
        socket.send(concatBytes(prefix, headerBytes, bodyBytes));
      } catch (err) {
        clearTimeout(timer);
        pendingJobs.delete(jobId);
        reject(err);
      }
    });

  const decodeText = (bytes) => (bytes ? decoder.decode(bytes) : '');

  window.__ssuBridge = {
    version: 1,

    ready() {
      try {
        const cm = window.g_FriendsUIApp && window.g_FriendsUIApp.m_CMInterface;
        if (!cm) return JSON.stringify({ ok: false, reason: 'no-app', url: location.href });
        if (!cm.BIsConnected()) return JSON.stringify({ ok: false, reason: 'disconnected', url: location.href });
        return JSON.stringify({ ok: true, steamid: cm.m_steamid.ConvertTo64BitString() });
      } catch (err) {
        return JSON.stringify({ ok: false, reason: String(err && err.message || err) });
      }
    },

    async beginUpload(fileSize, sha1Hex, ext, appId) {
      try {
        const filename = 'steamshowcase_' + crypto.randomUUID() + '.' + ext;
        const resp = await sendServiceCall(
          151,
          [
            [1, 0, appId],
            [2, 0, fileSize],
            [3, 2, filename],
            [4, 2, sha1Hex],
            [5, 0, 0],
          ],
          'Cloud.BeginHTTPUpload#1',
          45000
        );
        if (resp.result !== 1) {
          return JSON.stringify({ ok: false, reason: 'Steam EResult ' + resp.result });
        }
        const f = resp.fields;
        const host = decodeText(f[3] && f[3][0]);
        const path = decodeText(f[4] && f[4][0]);
        const useHttps = f[5] && f[5][0] === 1n;
        const headers = (f[6] || [])
          .map((raw) => decodeMessage(raw))
          .map((h) => [decodeText(h[1] && h[1][0]), decodeText(h[2] && h[2][0])])
          .filter(([k]) => Boolean(k));
        return JSON.stringify({
          ok: true,
          filename,
          url: (useHttps ? 'https://' : 'http://') + host + path,
          headers,
        });
      } catch (err) {
        return JSON.stringify({ ok: false, reason: String(err && err.message || err) });
      }
    },

    async commitUpload(appId, sha1Hex, filename) {
      try {
        const resp = await sendServiceCall(
          151,
          [
            [1, 0, 1],
            [2, 0, appId],
            [3, 2, sha1Hex],
            [4, 2, filename],
          ],
          'Cloud.CommitHTTPUpload#1',
          45000
        );
        return JSON.stringify({ ok: resp.result === 1, reason: 'Steam EResult ' + resp.result });
      } catch (err) {
        return JSON.stringify({ ok: false, reason: String(err && err.message || err) });
      }
    },

    async publishFile(cloudAppId, filename, consumerAppId, title, workshopFile, fileType) {
      try {
        const resp = await sendServiceCall(
          7311,
          [
            [1, 0, cloudAppId],
            [2, 2, filename],
            [3, 2, filename],
            [4, 0, consumerAppId],
            [5, 2, title],
            [6, 2, ''],
            [9, 0, workshopFile],
            [10, 0, 0],
            [11, 0, fileType],
            [12, 2, ''],
            [13, 0, 0],
            [14, 2, ''],
            [15, 2, ''],
          ],
          null,
          45000
        );
        const success = Number((resp.fields[1] && resp.fields[1][0]) || 0n);
        const id = resp.fields[2] && resp.fields[2][0] ? resp.fields[2][0].toString() : '0';
        return JSON.stringify({
          ok: success === 1 && id !== '0',
          id,
          reason: 'Steam EResult ' + success + ', id=' + id,
        });
      } catch (err) {
        return JSON.stringify({ ok: false, reason: String(err && err.message || err) });
      }
    },

    async updateDimensions(appId, publishedFileId, width, height) {
      try {
        const resp = await sendServiceCall(
          151,
          [
            [1, 0, appId],
            [2, 1, publishedFileId],
            [15, 0, width],
            [16, 0, height],
          ],
          'PublishedFile.Update#1',
          20000
        );
        return JSON.stringify({ ok: resp.result === 1, reason: 'Steam EResult ' + resp.result });
      } catch (err) {
        return JSON.stringify({ ok: false, reason: String(err && err.message || err) });
      }
    },
  };

  return 'ok';
})();
