import type { CSSProperties, ReactNode } from 'react';
import { useWebSocketStore } from '../../stores/websocketStore';
import { useCompilerStore } from '../../stores/compilerStore';
import { useEditorStore } from '../../stores/editorStore';
import type {
  UiEventPayload,
  UiSnapshot,
  UiWidgetSnapshot,
  UiWindowSnapshot,
} from '../../types/protocol';
import './UiPreview.css';

const SAFE_COLOR_RE =
  /^(?:#(?:[0-9a-fA-F]{3}|[0-9a-fA-F]{4}|[0-9a-fA-F]{6}|[0-9a-fA-F]{8})|(?:rgb|rgba|hsl|hsla)\(\s*[\d.,%\s/+-]+\s*\)|[a-zA-Z]{3,24})$/;
const SAFE_LENGTH_RE = /^\d+(?:\.\d+)?(?:px|rem|em|%)?$/;
const SAFE_SPACING_RE = /^(?:\d+(?:\.\d+)?(?:px|rem|em|%)?)(?:\s+\d+(?:\.\d+)?(?:px|rem|em|%)?){0,3}$/;
const SAFE_FONT_WEIGHTS = new Set([
  'normal',
  'bold',
  'lighter',
  'bolder',
  '100',
  '200',
  '300',
  '400',
  '500',
  '600',
  '700',
  '800',
  '900',
]);
const SAFE_TEXT_ALIGNS = new Set(['left', 'center', 'right', 'justify', 'start', 'end']);
const SAFE_OBJECT_FITS = new Set(['contain', 'cover', 'fill', 'none', 'scale-down']);
const SAFE_DATA_IMAGE_RE = /^data:image\/(?:png|jpeg|jpg|gif|webp|avif);base64,[A-Za-z0-9+/=\s]+$/i;

function sanitizeColor(raw: string): string | undefined {
  const trimmed = raw.trim();
  return SAFE_COLOR_RE.test(trimmed) ? trimmed : undefined;
}

function sanitizeLength(raw: string, minPx = 0, maxPx = 2000): string | undefined {
  const trimmed = raw.trim();
  if (trimmed === 'auto') return 'auto';
  if (!SAFE_LENGTH_RE.test(trimmed)) return undefined;
  const num = parseFloat(trimmed);
  if (!Number.isFinite(num)) return undefined;
  if (/^\d+(?:\.\d+)?$/.test(trimmed)) {
    const clamped = Math.min(Math.max(num, minPx), maxPx);
    return `${clamped}px`;
  }
  return trimmed;
}

function sanitizeSpacing(raw: string): string | undefined {
  const trimmed = raw.trim();
  if (!SAFE_SPACING_RE.test(trimmed)) return undefined;
  return trimmed
    .split(/\s+/)
    .map((part) => (/^\d+(?:\.\d+)?$/.test(part) ? `${Math.min(parseFloat(part), 256)}px` : part))
    .join(' ');
}

function mapAlignment(value?: string): CSSProperties['alignItems'] {
  switch (value) {
    case 'start':
    case 'flex-start':
      return 'flex-start';
    case 'center':
      return 'center';
    case 'end':
    case 'flex-end':
      return 'flex-end';
    case 'stretch':
      return 'stretch';
    default:
      return undefined;
  }
}

function mapJustify(value?: string): CSSProperties['justifyContent'] {
  switch (value) {
    case 'start':
    case 'flex-start':
      return 'flex-start';
    case 'center':
      return 'center';
    case 'end':
    case 'flex-end':
      return 'flex-end';
    case 'space-between':
    case 'between':
      return 'space-between';
    case 'space-around':
    case 'around':
      return 'space-around';
    case 'space-evenly':
    case 'evenly':
      return 'space-evenly';
    default:
      return undefined;
  }
}

function mapOverlayAlignment(value?: string): {
  alignItems: CSSProperties['alignItems'];
  justifyItems: CSSProperties['justifyItems'];
} {
  switch (value) {
    case 'top-start':
      return { alignItems: 'start', justifyItems: 'start' };
    case 'top-center':
      return { alignItems: 'start', justifyItems: 'center' };
    case 'top-end':
      return { alignItems: 'start', justifyItems: 'end' };
    case 'bottom-start':
      return { alignItems: 'end', justifyItems: 'start' };
    case 'bottom-center':
      return { alignItems: 'end', justifyItems: 'center' };
    case 'bottom-end':
      return { alignItems: 'end', justifyItems: 'end' };
    case 'center':
      return { alignItems: 'center', justifyItems: 'center' };
    default:
      return { alignItems: 'stretch', justifyItems: 'stretch' };
  }
}

/**
 * Map allowlisted widget style entries to safe React inline styles.
 */
function mapWidgetStyles(widget: UiWidgetSnapshot): CSSProperties {
  const style: CSSProperties = {};

  if (typeof widget.intProps.width === 'number' && widget.intProps.width > 0) {
    style.width = `${Math.min(widget.intProps.width, 2000)}px`;
  }
  if (typeof widget.intProps.height === 'number' && widget.intProps.height > 0) {
    style.height = `${Math.min(widget.intProps.height, 2000)}px`;
  }
  if (typeof widget.floatProps.opacity === 'number' && Number.isFinite(widget.floatProps.opacity)) {
    style.opacity = Math.min(Math.max(widget.floatProps.opacity, 0), 1);
  }

  for (const [key, rawValue] of Object.entries(widget.styles)) {
    const value = rawValue.trim();
    switch (key) {
      case 'color': {
        const c = sanitizeColor(value);
        if (c) style.color = c;
        break;
      }
      case 'backgroundColor':
      case 'background_color': {
        const c = sanitizeColor(value);
        if (c) style.backgroundColor = c;
        break;
      }
      case 'fontSize':
      case 'font_size': {
        const len = sanitizeLength(value, 8, 96);
        if (len && len !== 'auto') style.fontSize = len;
        break;
      }
      case 'fontWeight':
      case 'font_weight': {
        if (SAFE_FONT_WEIGHTS.has(value)) {
          style.fontWeight = value as CSSProperties['fontWeight'];
        }
        break;
      }
      case 'padding': {
        const sp = sanitizeSpacing(value);
        if (sp) style.padding = sp;
        break;
      }
      case 'margin': {
        const sp = sanitizeSpacing(value);
        if (sp) style.margin = sp;
        break;
      }
      case 'borderRadius':
      case 'border_radius': {
        const len = sanitizeLength(value, 0, 128);
        if (len && len !== 'auto') style.borderRadius = len;
        break;
      }
      case 'opacity': {
        const n = parseFloat(value);
        if (Number.isFinite(n)) {
          style.opacity = Math.min(Math.max(n, 0), 1);
        }
        break;
      }
      case 'width': {
        const len = sanitizeLength(value, 0, 2000);
        if (len) style.width = len;
        break;
      }
      case 'height': {
        const len = sanitizeLength(value, 0, 2000);
        if (len) style.height = len;
        break;
      }
      case 'textAlign':
      case 'text_align': {
        if (SAFE_TEXT_ALIGNS.has(value)) {
          style.textAlign = value as CSSProperties['textAlign'];
        }
        break;
      }
      default:
        break;
    }
  }

  return style;
}

/**
 * Restrict Image `src` to safe HTTP(S) or raster base64 data URLs.
 * Explicitly blocks `javascript:`, `vbscript:`, `data:text/html`, and SVG data URLs.
 */
function sanitizeImageUrl(raw: string | undefined): string | null {
  if (!raw) return null;
  const trimmed = raw.trim();
  if (!trimmed) return null;

  if (SAFE_DATA_IMAGE_RE.test(trimmed)) {
    return trimmed;
  }

  try {
    const parsed = new URL(trimmed);
    if (parsed.protocol === 'https:' || parsed.protocol === 'http:') {
      return parsed.href;
    }
  } catch {
    return null;
  }

  return null;
}

interface WidgetNodeProps {
  widgetId: number;
  snapshot: UiSnapshot;
  interactive: boolean;
  onEvent: (widgetId: number, event: string, payload?: UiEventPayload) => void;
  ancestors: Set<number>;
}

function WidgetNode({
  widgetId,
  snapshot,
  interactive,
  onEvent,
  ancestors,
}: WidgetNodeProps): ReactNode {
  if (ancestors.has(widgetId)) {
    return null;
  }

  const widget = snapshot.widgets[String(widgetId)];
  if (!widget) {
    return null;
  }

  if (widget.boolProps.visible === false) {
    return null;
  }

  const nextAncestors = new Set(ancestors);
  nextAncestors.add(widgetId);

  const enabled = widget.boolProps.enabled !== false;
  const canInteract = interactive && enabled;
  const baseStyle = mapWidgetStyles(widget);
  const logicalId = widget.strProps.id;
  const hasEvent = (name: string) => widget.events.includes(name);

  const focusHandlers = {
    onFocus: canInteract && hasEvent('focus') ? () => onEvent(widget.id, 'focus') : undefined,
    onBlur: canInteract && hasEvent('blur') ? () => onEvent(widget.id, 'blur') : undefined,
  };

  const renderChildren = () =>
    widget.children.map((childId) => (
      <WidgetNode
        key={childId}
        widgetId={childId}
        snapshot={snapshot}
        interactive={interactive}
        onEvent={onEvent}
        ancestors={nextAncestors}
      />
    ));

  const paddingPx =
    typeof widget.intProps.padding === 'number' && widget.intProps.padding > 0
      ? `${Math.min(widget.intProps.padding, 128)}px`
      : undefined;

  switch (widget.kind) {
    case 'vbox': {
      const style: CSSProperties = {
        gap:
          typeof widget.intProps.spacing === 'number'
            ? `${Math.max(0, Math.min(widget.intProps.spacing, 128))}px`
            : undefined,
        padding: paddingPx,
        alignItems: mapAlignment(widget.strProps.align),
        justifyContent: mapJustify(widget.strProps.justify),
        ...baseStyle,
      };
      return (
        <div
          className="liui-vbox"
          style={style}
          data-widget-kind="vbox"
          data-widget-id={logicalId}
        >
          {renderChildren()}
        </div>
      );
    }

    case 'hbox': {
      const style: CSSProperties = {
        gap:
          typeof widget.intProps.spacing === 'number'
            ? `${Math.max(0, Math.min(widget.intProps.spacing, 128))}px`
            : undefined,
        padding: paddingPx,
        alignItems: mapAlignment(widget.strProps.align),
        justifyContent: mapJustify(widget.strProps.justify),
        ...baseStyle,
      };
      return (
        <div
          className="liui-hbox"
          style={style}
          data-widget-kind="hbox"
          data-widget-id={logicalId}
        >
          {renderChildren()}
        </div>
      );
    }

    case 'grid': {
      const cols = Math.max(1, Math.min(widget.intProps.columns ?? 2, 12));
      const style: CSSProperties = {
        gridTemplateColumns: `repeat(${cols}, minmax(0, 1fr))`,
        rowGap:
          typeof widget.intProps.row_gap === 'number'
            ? `${Math.max(0, Math.min(widget.intProps.row_gap, 128))}px`
            : undefined,
        columnGap:
          typeof widget.intProps.column_gap === 'number'
            ? `${Math.max(0, Math.min(widget.intProps.column_gap, 128))}px`
            : undefined,
        padding: paddingPx,
        ...baseStyle,
      };
      return (
        <div
          className="liui-grid"
          style={style}
          data-widget-kind="grid"
          data-widget-id={logicalId}
        >
          {renderChildren()}
        </div>
      );
    }

    case 'scroll_view': {
      const direction = widget.strProps.direction ?? 'vertical';
      const style: CSSProperties = {
        overflowX: direction === 'horizontal' || direction === 'both' ? 'auto' : 'hidden',
        overflowY: direction === 'vertical' || direction === 'both' ? 'auto' : 'hidden',
        padding: paddingPx,
        ...baseStyle,
      };
      return (
        <div
          className="liui-scroll-view"
          style={style}
          data-widget-kind="scroll_view"
          data-widget-id={logicalId}
        >
          {renderChildren()}
        </div>
      );
    }

    case 'panel': {
      const title = widget.strProps.title;
      const style: CSSProperties = {
        padding: paddingPx,
        ...baseStyle,
      };
      return (
        <section
          className="liui-panel"
          style={style}
          data-widget-kind="panel"
          data-widget-id={logicalId}
        >
          {title && <div className="liui-panel-title">{title}</div>}
          <div className="liui-panel-body">{renderChildren()}</div>
        </section>
      );
    }

    case 'card': {
      const title = widget.strProps.title;
      const elevation = Math.max(0, Math.min(widget.intProps.elevation ?? 1, 5));
      const style: CSSProperties = {
        padding: paddingPx,
        ...baseStyle,
      };
      return (
        <section
          className={`liui-card liui-elevation-${elevation}`}
          style={style}
          data-widget-kind="card"
          data-widget-id={logicalId}
        >
          {title && <div className="liui-card-title">{title}</div>}
          <div className="liui-card-body">{renderChildren()}</div>
        </section>
      );
    }

    case 'spacer': {
      const size = widget.intProps.size ?? 0;
      const style: CSSProperties =
        size > 0
          ? {
              flex: `0 0 ${Math.min(size, 512)}px`,
              width: `${Math.min(size, 512)}px`,
              height: `${Math.min(size, 512)}px`,
              ...baseStyle,
            }
          : { flex: '1 1 auto', ...baseStyle };
      return <div className="liui-spacer" style={style} aria-hidden="true" />;
    }

    case 'divider': {
      const isVertical = widget.strProps.orientation === 'vertical';
      const thickness = Math.max(1, Math.min(widget.intProps.thickness ?? 1, 16));
      const style: CSSProperties = isVertical
        ? { width: `${thickness}px`, alignSelf: 'stretch', ...baseStyle }
        : { height: `${thickness}px`, width: '100%', ...baseStyle };
      return (
        <div
          role="separator"
          aria-orientation={isVertical ? 'vertical' : 'horizontal'}
          className={`liui-divider ${isVertical ? 'vertical' : 'horizontal'}`}
          style={style}
        />
      );
    }

    case 'overlay': {
      const { alignItems, justifyItems } = mapOverlayAlignment(widget.strProps.alignment);
      const style: CSSProperties = {
        alignItems,
        justifyItems,
        padding: paddingPx,
        ...baseStyle,
      };
      return (
        <div
          className="liui-overlay"
          style={style}
          data-widget-kind="overlay"
          data-widget-id={logicalId}
        >
          {renderChildren()}
        </div>
      );
    }

    case 'modal': {
      if (widget.boolProps.open === false) {
        return null;
      }
      const title = widget.strProps.title ?? 'Dialog';
      return (
        <div className="liui-modal-backdrop" data-widget-kind="modal" data-widget-id={logicalId}>
          <div
            className="liui-modal-dialog"
            role="dialog"
            aria-modal="true"
            aria-label={title}
            style={{ padding: paddingPx, ...baseStyle }}
          >
            <div className="liui-modal-header">
              <span className="liui-modal-title">{title}</span>
              <button
                type="button"
                className="liui-modal-close"
                aria-label="Close modal"
                disabled={!canInteract}
                onClick={() => onEvent(widget.id, 'close')}
              >
                ×
              </button>
            </div>
            <div className="liui-modal-body">{renderChildren()}</div>
          </div>
        </div>
      );
    }

    case 'fragment': {
      return <div className="liui-fragment">{renderChildren()}</div>;
    }

    case 'label': {
      const fontSize =
        typeof widget.intProps.font_size === 'number' && widget.intProps.font_size > 0
          ? `${Math.min(Math.max(widget.intProps.font_size, 8), 96)}px`
          : undefined;
      const style: CSSProperties = {
        fontSize,
        ...baseStyle,
      };
      return (
        <span
          className="liui-label"
          style={style}
          data-widget-kind="label"
          data-widget-id={logicalId}
          onClick={canInteract && hasEvent('click') ? () => onEvent(widget.id, 'click') : undefined}
        >
          {widget.strProps.text ?? ''}
        </span>
      );
    }

    case 'button': {
      const isPrimary =
        widget.boolProps.primary === true || widget.strProps.variant === 'primary';
      const variant = widget.strProps.variant;
      const variantClass = isPrimary
        ? 'primary'
        : variant === 'outline'
        ? 'outline'
        : 'secondary';
      return (
        <button
          type="button"
          className={`liui-button ${variantClass}`}
          style={baseStyle}
          disabled={!canInteract}
          data-widget-kind="button"
          data-widget-id={logicalId}
          onClick={() => {
            if (canInteract) {
              onEvent(widget.id, 'click');
            }
          }}
          {...focusHandlers}
        >
          {widget.strProps.text ?? ''}
        </button>
      );
    }

    case 'text_field': {
      const readOnly = widget.boolProps.readonly === true;
      return (
        <input
          type="text"
          className="liui-text-field"
          style={baseStyle}
          value={widget.strProps.text ?? ''}
          placeholder={widget.strProps.placeholder ?? ''}
          readOnly={readOnly}
          disabled={!canInteract}
          aria-label={widget.strProps.placeholder || logicalId || 'Text field'}
          data-widget-kind="text_field"
          data-widget-id={logicalId}
          onChange={(e) => {
            if (canInteract && !readOnly) {
              onEvent(widget.id, 'change', { kind: 'str', value: e.target.value });
            }
          }}
          onKeyDown={(e) => {
            if (e.key === 'Enter' && canInteract) {
              onEvent(widget.id, 'submit');
            }
          }}
          {...focusHandlers}
        />
      );
    }

    case 'checkbox': {
      const checked = widget.boolProps.checked === true;
      return (
        <label
          className={`liui-checkbox ${!canInteract ? 'disabled' : ''}`}
          style={baseStyle}
          data-widget-kind="checkbox"
          data-widget-id={logicalId}
        >
          <input
            type="checkbox"
            checked={checked}
            disabled={!canInteract}
            onChange={(e) => {
              if (canInteract) {
                onEvent(widget.id, 'change', { kind: 'bool', value: e.target.checked });
              }
            }}
            {...focusHandlers}
          />
          <span>{widget.strProps.label ?? ''}</span>
        </label>
      );
    }

    case 'slider': {
      const min = widget.floatProps.min ?? 0;
      const max = widget.floatProps.max ?? 100;
      const value = widget.floatProps.value ?? min;
      const step =
        typeof widget.floatProps.step === 'number' && widget.floatProps.step > 0
          ? widget.floatProps.step
          : 'any';
      return (
        <div
          className="liui-slider-wrapper"
          style={baseStyle}
          data-widget-kind="slider"
          data-widget-id={logicalId}
        >
          <input
            type="range"
            className="liui-slider"
            min={min}
            max={max}
            step={step}
            value={value}
            disabled={!canInteract}
            aria-label={logicalId || 'Slider'}
            onChange={(e) => {
              if (canInteract) {
                const next = Number(e.target.value);
                if (Number.isFinite(next)) {
                  onEvent(widget.id, 'change', { kind: 'float', value: next });
                }
              }
            }}
            {...focusHandlers}
          />
          <span className="liui-slider-value">{Number.isInteger(value) ? value : value.toFixed(1)}</span>
        </div>
      );
    }

    case 'progress_bar': {
      const indeterminate = widget.boolProps.indeterminate === true;
      const min = widget.floatProps.min ?? 0;
      const max = widget.floatProps.max ?? 1;
      const rawValue = widget.floatProps.value ?? min;
      const span = max > min ? max - min : 1;
      const normalized = Math.min(Math.max(rawValue - min, 0), span);
      return (
        <progress
          className="liui-progress"
          style={baseStyle}
          max={span}
          value={indeterminate ? undefined : normalized}
          aria-label={logicalId || 'Progress'}
          data-widget-kind="progress_bar"
          data-widget-id={logicalId}
        />
      );
    }

    case 'image': {
      const safeSrc = sanitizeImageUrl(widget.strProps.src);
      const alt = widget.strProps.alt ?? '';
      const rawFit = widget.strProps.fit;
      const objectFit: CSSProperties['objectFit'] =
        rawFit && SAFE_OBJECT_FITS.has(rawFit)
          ? (rawFit as CSSProperties['objectFit'])
          : 'contain';

      if (!safeSrc) {
        return (
          <div
            className="liui-image-placeholder"
            style={baseStyle}
            role="img"
            aria-label={alt || 'Image placeholder'}
            data-widget-kind="image"
            data-widget-id={logicalId}
          >
            <span>{alt || 'Image'}</span>
          </div>
        );
      }

      return (
        <img
          className="liui-image"
          src={safeSrc}
          alt={alt}
          referrerPolicy="no-referrer"
          style={{ objectFit, ...baseStyle }}
          data-widget-kind="image"
          data-widget-id={logicalId}
        />
      );
    }

    default: {
      return (
        <div className="liui-unknown" style={baseStyle} data-widget-kind={widget.kind}>
          {renderChildren()}
        </div>
      );
    }
  }
}

interface WindowCardProps {
  win: UiWindowSnapshot;
  snapshot: UiSnapshot;
  onEvent: (widgetId: number, event: string, payload?: UiEventPayload) => void;
}

function WindowCard({ win, snapshot, onEvent }: WindowCardProps) {
  const widthPx = Math.min(Math.max(win.width, 240), 960);
  const minHeightPx = Math.min(Math.max(win.height, 140), 640);

  return (
    <div
      className="liui-window-card"
      style={{ width: `${widthPx}px`, minHeight: `${minHeightPx}px` }}
      data-testid={`ui-window-${win.id}`}
    >
      <div className="liui-window-titlebar">
        <div className="liui-window-title-group">
          <span className="liui-window-title">{win.title}</span>
          <span className="liui-window-dims">
            {win.width} × {win.height}
          </span>
        </div>
        <button
          type="button"
          className="liui-window-close"
          aria-label={`Close ${win.title}`}
          disabled={!snapshot.running}
          onClick={() => onEvent(win.id, 'close')}
          data-testid={`ui-window-close-${win.id}`}
        >
          ×
        </button>
      </div>
      <div className="liui-window-body">
        {win.contentId !== null ? (
          <WidgetNode
            widgetId={win.contentId}
            snapshot={snapshot}
            interactive={snapshot.running}
            onEvent={onEvent}
            ancestors={new Set()}
          />
        ) : (
          <div className="liui-window-empty">Empty window</div>
        )}
      </div>
    </div>
  );
}

export function UiPreview() {
  const { uiSnapshot, uiStatus, uiError, sendUiEvent, clearUiError } = useWebSocketStore();
  const { errors: compileErrors } = useCompilerStore();
  const { language } = useEditorStore();

  const isLive = Boolean(uiSnapshot?.running);
  const hasSnapshot = uiSnapshot !== null;
  const visibleWindows = uiSnapshot ? uiSnapshot.windows.filter((w) => w.visible) : [];

  return (
    <div className="ui-preview" data-testid="ui-preview">
      <div className="ui-preview-toolbar">
        <div className="ui-preview-status">
          {hasSnapshot ? (
            <span
              className={`ui-status-badge ${isLive ? 'live' : 'closed'}`}
              data-testid="ui-status-badge"
            >
              <span className="ui-status-dot" aria-hidden="true" />
              {isLive ? 'Live' : 'Closed'}
            </span>
          ) : (
            <span className="ui-status-badge idle" data-testid="ui-status-badge">
              Idle
            </span>
          )}
          {hasSnapshot && (
            <span className="ui-widget-count">
              {Object.keys(uiSnapshot.widgets).length} widget(s)
            </span>
          )}
        </div>
      </div>

      {uiError && (
        <div className="ui-preview-error" role="alert" data-testid="ui-runtime-error">
          <span>{uiError}</span>
          <button
            type="button"
            className="ui-error-dismiss"
            onClick={clearUiError}
            aria-label="Dismiss error"
          >
            ×
          </button>
        </div>
      )}

      {!hasSnapshot ? (
        <div className="ui-preview-empty" data-testid="ui-preview-empty">
          {language === 'liui' && compileErrors.length > 0 && uiStatus === 'error' ? (
            <div className="ui-compile-errors">
              <div className="ui-compile-errors-title">Compilation failed</div>
              {compileErrors.map((err, idx) => (
                <div key={idx} className="ui-compile-error-line">
                  {err.line !== null ? `Line ${err.line}${err.column ? `:${err.column}` : ''}: ` : ''}
                  {err.message}
                </div>
              ))}
            </div>
          ) : (
            <p className="ui-empty-message">
              Click Run on a .liui file to launch the interactive UI preview
            </p>
          )}
        </div>
      ) : visibleWindows.length === 0 ? (
        <div className="ui-preview-empty" data-testid="ui-preview-closed">
          <p className="ui-empty-message">
            UI window closed. Click Run to launch the preview again.
          </p>
        </div>
      ) : (
        <div className="ui-preview-stage" data-testid="ui-preview-stage">
          {visibleWindows.map((win) => (
            <WindowCard
              key={win.id}
              win={win}
              snapshot={uiSnapshot}
              onEvent={sendUiEvent}
            />
          ))}
        </div>
      )}
    </div>
  );
}
