import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useState,
  type ReactNode,
} from 'react';
import { api, isTauriRuntime } from '../types/ipc';

export type AppLang = 'zh-CN' | 'en';

const STORAGE_KEY = 'heyosync.lang';

export function normalizeLang(raw?: string | null): AppLang {
  const lower = (raw ?? '').trim().toLowerCase();
  if (lower === 'en' || lower.startsWith('en-') || lower.startsWith('en_')) {
    return 'en';
  }
  return 'zh-CN';
}

function detectInitialLang(): AppLang {
  const saved = localStorage.getItem(STORAGE_KEY);
  if (saved) return normalizeLang(saved);
  return normalizeLang(typeof navigator !== 'undefined' ? navigator.language : 'zh-CN');
}

interface I18nContextValue {
  lang: AppLang;
  isEn: boolean;
  setLang: (next: AppLang) => void;
  toggleLang: () => void;
  /** 简洁双语选择器：中文界面返回 zh，英文界面返回 en */
  bi: (zh: string, en: string) => string;
}

const I18nContext = createContext<I18nContextValue>({
  lang: 'zh-CN',
  isEn: false,
  setLang: () => {},
  toggleLang: () => {},
  bi: (zh) => zh,
});

export function I18nProvider({ children }: { children: ReactNode }) {
  const [lang, setLangState] = useState<AppLang>(detectInitialLang);

  // 初始化时与 Rust 后端同步语言（持久化优先，否则同步浏览器/系统语言，确保托盘与电视端从首次连接即一致）
  useEffect(() => {
    document.documentElement.lang = lang;
    if (!isTauriRuntime()) return;
    let disposed = false;
    api
      .getAppLanguage()
      .then((saved) => {
        if (disposed) return;
        if (saved) {
          const normalized = normalizeLang(saved);
          setLangState(normalized);
          localStorage.setItem(STORAGE_KEY, normalized);
          document.documentElement.lang = normalized;
          void api.setAppLanguage(normalized, false).catch(() => {});
        } else {
          void api.setAppLanguage(lang, false).catch(() => {});
        }
      })
      .catch(() => {});
    return () => {
      disposed = true;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const setLang = useCallback((next: AppLang) => {
    const normalized = normalizeLang(next);
    setLangState(normalized);
    localStorage.setItem(STORAGE_KEY, normalized);
    document.documentElement.lang = normalized;
    if (isTauriRuntime()) {
      void api.setAppLanguage(normalized, true).catch(() => {});
    }
  }, []);

  const toggleLang = useCallback(() => {
    setLang(lang === 'en' ? 'zh-CN' : 'en');
  }, [lang, setLang]);

  const bi = useCallback((zh: string, en: string) => (lang === 'en' ? en : zh), [lang]);

  const value = useMemo<I18nContextValue>(
    () => ({
      lang,
      isEn: lang === 'en',
      setLang,
      toggleLang,
      bi,
    }),
    [lang, setLang, toggleLang, bi],
  );

  return <I18nContext.Provider value={value}>{children}</I18nContext.Provider>;
}

export function useI18n(): I18nContextValue {
  return useContext(I18nContext);
}
