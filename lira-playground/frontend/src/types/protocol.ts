/**
 * WebSocket Protocol Type Definitions
 * For communication between frontend and Rust backend
 */

import type { Program } from './ast';
import type { FiberId, ChannelId, FiberState, FiberCallFrame } from './vm';

/** Payload attached to an incoming interactive UI event */
export type UiEventPayload =
  | { kind: 'str'; value: string }
  | { kind: 'bool'; value: boolean }
  | { kind: 'float'; value: number }
  | { kind: 'resize'; width: number; height: number };

/** Snapshot of a top-level GUI window from the backend */
export interface UiWindowSnapshot {
  id: number;
  title: string;
  width: number;
  height: number;
  visible: boolean;
  contentId: number | null;
}

/** Snapshot of a live GUI widget from the backend */
export interface UiWidgetSnapshot {
  id: number;
  kind: string;
  children: number[];
  strProps: Record<string, string>;
  intProps: Record<string, number>;
  floatProps: Record<string, number>;
  boolProps: Record<string, boolean>;
  styles: Record<string, string>;
  events: string[];
}

/** Serializable snapshot of the live declarative UI session */
export interface UiSnapshot {
  windows: UiWindowSnapshot[];
  widgets: Record<string, UiWidgetSnapshot>;
  activeWindow: number | null;
  running: boolean;
  quitRequested: boolean;
}

/** Messages sent from client to server */
export type ClientMessage =
  | { type: 'check'; source: string }
  | { type: 'checkUi'; source: string }
  | { type: 'runUi'; source: string }
  | { type: 'uiEvent'; widgetId: number; event: string; payload?: UiEventPayload }
  | { type: 'stopUi' }
  | { type: 'run'; source: string; fiberMode?: boolean }
  | { type: 'debug'; source: string; breakpoints: number[]; fiberMode?: boolean }
  | { type: 'setBreakpoints'; breakpoints: number[] }
  | { type: 'continue' }
  | { type: 'stepInstruction' }
  | { type: 'stepLine' }
  | { type: 'stepInto' }
  | { type: 'stepOver' }
  | { type: 'stepOut' }
  | { type: 'inspectVariable'; name: string }
  | { type: 'inspectLocals' }
  | { type: 'inspectStack' }
  | { type: 'pause' }
  | { type: 'stop' }
  | { type: 'getAst'; source: string }
  | { type: 'ping' };

/** Messages sent from server to client */
export type ServerMessage =
  | { type: 'compileSuccess'; ast: Program | null; bytecodeSize: number }
  | { type: 'compileError'; errors: CompileError[] }
  | { type: 'output'; text: string }
  | { type: 'finished'; exitCode: number; durationMs: number }
  | { type: 'runtimeError'; message: string; location: SourceLocation | null }
  | { type: 'breakpointHit'; line: number; column: number; ip: number }
  | { type: 'paused'; line: number; column: number; ip: number }
  | { type: 'stepCompleted'; line: number; column: number; ip: number }
  | { type: 'variableValue'; name: string; value: string; typeName: string }
  | { type: 'locals'; locals: VariableInfo[] }
  | { type: 'stack'; stack: string[] }
  | { type: 'ast'; ast: Program }
  | { type: 'vmStateUpdate'; state: DebugVmState }
  | { type: 'vmStateJson'; state: VmStateJson }
  | { type: 'fiberSpawned'; fiber: FiberInfo }
  | { type: 'fiberStateChanged'; fiberId: FiberId; newState: string }
  | { type: 'channelCreated'; channel: ChannelInfo }
  | { type: 'channelMessage'; channelId: ChannelId; operation: 'send' | 'receive'; value: string }
  | { type: 'pong' }
  | { type: 'timeoutWarning'; secondsRemaining: number }
  | { type: 'stopped' }
  | { type: 'breakpointsSet'; breakpoints: number[] }
  | { type: 'uiTree'; snapshot: UiSnapshot }
  | { type: 'uiClosed' };

/** Compilation error */
export interface CompileError {
  message: string;
  line: number | null;
  column: number | null;
  severity: ErrorSeverity;
}

/** Error severity levels */
export type ErrorSeverity = 'error' | 'warning' | 'hint';

/** Source location */
export interface SourceLocation {
  line: number;
  column: number;
  file: string | null;
}

/** Rich value types for structured value inspection */
export type ValueJson =
  | { type: 'Null' }
  | { type: 'Bool'; value: boolean }
  | { type: 'Int'; value: number }
  | { type: 'Float'; value: number }
  | { type: 'String'; value: string }
  | { type: 'Array'; elements: ValueJson[] }
  | { type: 'Tuple'; elements: ValueJson[] }
  | { type: 'Object'; fields: Record<string, ValueJson> }
  | { type: 'Function'; codeOffset: number }
  | { type: 'Closure'; codeOffset: number; captures: ValueJson[] }
  | { type: 'Fiber'; id: number }
  | { type: 'Channel'; id: number };

/** Variable info for inspection */
export interface VariableInfo {
  name: string;
  value: ValueJson;
  typeName: string;
}

/** Call frame info for stack trace */
export interface CallFrameInfo {
  functionName: string | null;
  line: number | null;
  ip: number;
}

/** Debug VM state for vmStateUpdate messages */
export interface DebugVmState {
  executionState: string;
  ip: number;
  line: number | null;
  column: number | null;
  stack: ValueJson[];
  locals: VariableInfo[];
  callStack: string[];
  output: string[];
}

/** Fiber info for state updates */
export interface FiberInfo {
  id: FiberId;
  state: string;
  ip: number;
}

/** Channel info for state updates */
export interface ChannelInfo {
  id: ChannelId;
  capacity: number;
  bufferSize: number;
  closed: boolean;
}

/** A single fiber in a full scheduler snapshot (mirrors backend FiberStateJson) */
export interface FiberStateJson {
  id: FiberId;
  state: FiberState;
  ip: number;
  stack: ValueJson[];
  locals: ValueJson[];
  callStack: FiberCallFrame[];
  result: ValueJson | null;
}

/** A single channel in a full scheduler snapshot (mirrors backend ChannelStateJson) */
export interface ChannelStateJson {
  id: ChannelId;
  buffer: ValueJson[];
  capacity: number;
  receivers: FiberId[];
  senders: { fiberId: FiberId; value: ValueJson }[];
  closed: boolean;
}

/**
 * Full fiber/channel scheduler state, emitted after every fiber-mode drive
 * (initial run, each step/continue, breakpoint pauses). Mirrors the backend
 * `VmStateJson`. Fibers and channels arrive as arrays (sorted by id).
 */
export interface VmStateJson {
  fibers: FiberStateJson[];
  channels: ChannelStateJson[];
  currentFiberId: FiberId | null;
  readyQueue: FiberId[];
  output: string[];
  exitCode: number | null;
}

/** Helper to create client messages */
export const createClientMessage = {
  check: (source: string): ClientMessage => ({ type: 'check', source }),
  checkUi: (source: string): ClientMessage => ({ type: 'checkUi', source }),
  runUi: (source: string): ClientMessage => ({ type: 'runUi', source }),
  uiEvent: (widgetId: number, event: string, payload?: UiEventPayload): ClientMessage =>
    payload !== undefined
      ? { type: 'uiEvent', widgetId, event, payload }
      : { type: 'uiEvent', widgetId, event },
  stopUi: (): ClientMessage => ({ type: 'stopUi' }),
  run: (source: string, fiberMode = false): ClientMessage => ({ type: 'run', source, fiberMode }),
  debug: (source: string, breakpoints: number[] = [], fiberMode = false): ClientMessage => ({ type: 'debug', source, breakpoints, fiberMode }),
  setBreakpoints: (breakpoints: number[]): ClientMessage => ({ type: 'setBreakpoints', breakpoints }),
  continue: (): ClientMessage => ({ type: 'continue' }),
  stepInstruction: (): ClientMessage => ({ type: 'stepInstruction' }),
  stepLine: (): ClientMessage => ({ type: 'stepLine' }),
  stepInto: (): ClientMessage => ({ type: 'stepInto' }),
  stepOver: (): ClientMessage => ({ type: 'stepOver' }),
  stepOut: (): ClientMessage => ({ type: 'stepOut' }),
  inspectVariable: (name: string): ClientMessage => ({ type: 'inspectVariable', name }),
  inspectLocals: (): ClientMessage => ({ type: 'inspectLocals' }),
  inspectStack: (): ClientMessage => ({ type: 'inspectStack' }),
  pause: (): ClientMessage => ({ type: 'pause' }),
  stop: (): ClientMessage => ({ type: 'stop' }),
  getAst: (source: string): ClientMessage => ({ type: 'getAst', source }),
  ping: (): ClientMessage => ({ type: 'ping' }),
};
