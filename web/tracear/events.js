/** Minimal typed event emitter (no dependencies — SDK size budget). */
export class Emitter {
    constructor() {
        this.listeners = new Map();
    }
    /** Returns an unsubscribe function. */
    on(event, cb) {
        let set = this.listeners.get(event);
        if (!set) {
            set = new Set();
            this.listeners.set(event, set);
        }
        set.add(cb);
        return () => {
            set.delete(cb);
        };
    }
    emit(event, payload) {
        const set = this.listeners.get(event);
        if (!set)
            return;
        for (const cb of set)
            cb(payload);
    }
    clear() {
        this.listeners.clear();
    }
}
