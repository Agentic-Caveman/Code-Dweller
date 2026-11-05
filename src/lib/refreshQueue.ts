/** Share duplicate reads; watchers can request one fresh pass after an in-flight snapshot. */
export function createRefreshQueue() {
  const requests = new Map<string, { promise: Promise<void>; running: boolean; again: boolean }>();
  return (key: string, refresh: () => Promise<void>, rerun = false): Promise<void> => {
    const existing = requests.get(key);
    if (existing) {
      if (rerun && existing.running) existing.again = true;
      return existing.promise;
    }
    const request = { promise: Promise.resolve(), running: false, again: false };
    request.promise = Promise.resolve().then(async () => {
      request.running = true;
      do {
        request.again = false;
        await refresh();
      } while (request.again);
    }).finally(() => { requests.delete(key); });
    requests.set(key, request);
    return request.promise;
  };
}
