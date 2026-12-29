import { useEditorStore } from '../../stores/editorStore';
import { MonacoEditor } from './MonacoEditor';
import './EditorPanel.css';

export function EditorPanel() {
  const { language, setLanguage } = useEditorStore();

  return (
    <div className="panel editor-panel" data-testid="editor-panel">
      <div className="panel-header">
        <span>Editor</span>
        <div
          className="language-switcher"
          role="group"
          aria-label="Source language mode"
          data-testid="language-switcher"
        >
          <button
            type="button"
            className={`language-mode-btn ${language === 'lira' ? 'active' : ''}`}
            aria-pressed={language === 'lira'}
            onClick={() => setLanguage('lira')}
            data-testid="mode-lira"
          >
            .li
          </button>
          <button
            type="button"
            className={`language-mode-btn ${language === 'liui' ? 'active' : ''}`}
            aria-pressed={language === 'liui'}
            onClick={() => setLanguage('liui')}
            data-testid="mode-liui"
          >
            .liui
          </button>
        </div>
      </div>
      <div className="panel-content editor-content" data-testid="editor-content">
        <MonacoEditor />
      </div>
    </div>
  );
}
