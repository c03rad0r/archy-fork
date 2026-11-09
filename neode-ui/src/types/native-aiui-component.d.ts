import type { ComponentOptionsMixin, DefineComponent } from 'vue'

/** Public SFC boundary: NativeShell accepts no props and emits no events.
 * Its behavior is connected through NativeRequest/NativeResponse. The complete
 * implementation is checked by aiui/packages/app/tsconfig.json before build;
 * dashboard source retains its own stricter compiler options and Vue types.
 */
declare const NativeShell: DefineComponent<Record<string, never>, Record<string, never>, Record<string, never>, Record<string, never>, Record<string, never>, ComponentOptionsMixin, ComponentOptionsMixin, Record<string, never>>
export default NativeShell
