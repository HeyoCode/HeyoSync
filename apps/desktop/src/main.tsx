import React from 'react';
import ReactDOM from 'react-dom/client';
import { App } from './App';
import { I18nProvider } from './i18n';
import { isTauriRuntime } from './types/ipc';
import './styles/tokens.css';

if (!isTauriRuntime()) {
  document.documentElement.dataset.env = 'browser';
}

ReactDOM.createRoot(document.getElementById('root')!).render(
  <React.StrictMode>
    <I18nProvider>
      <App />
    </I18nProvider>
  </React.StrictMode>,
);
