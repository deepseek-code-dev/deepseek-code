import React, { useState, useEffect, useCallback } from 'react';
import { h5API, H5TokenInfo } from '../utils/tauriAPI';
import QRCode from './QRCode';
import { copyToClipboard } from '../utils/clipboard';
import { useI18n } from '../hooks/useI18n';
import Modal from './ui/Modal';
import { bridgeOrigin } from '../services/bridgeConnection';

interface H5AccessPanelProps {
  conversationId: string;
  onClose: () => void;
}

const EXPIRY_OPTIONS = [
  { value: 15, key: 'h5.minutes', n: 15 },
  { value: 30, key: 'h5.minutes', n: 30 },
  { value: 60, key: 'h5.hour', n: 1 },
  { value: 120, key: 'h5.hours', n: 2 },
  { value: 360, key: 'h5.hours', n: 6 },
  { value: 1440, key: 'h5.hours', n: 24 },
];

const H5AccessPanel: React.FC<H5AccessPanelProps> = ({ conversationId, onClose }) => {
  const { t } = useI18n();
  const [tokens, setTokens] = useState<H5TokenInfo[]>([]);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [generatedToken, setGeneratedToken] = useState<H5TokenInfo | null>(null);
  const [ttlMinutes, setTtlMinutes] = useState(60);
  const [now, setNow] = useState(Date.now());
  const [copiedUrl, setCopiedUrl] = useState(false);

  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, []);

  const loadTokens = useCallback(async () => {
    try {
      const list = await h5API.listTokens(conversationId);
      setTokens(list);
    } catch (err) {
      console.error('[H5AccessPanel] loadTokens FAILED:', err);
    }
  }, [conversationId]);

  useEffect(() => { void loadTokens(); }, [loadTokens]);

  const handleGenerate = async () => {
    console.log('[H5AccessPanel] handleGenerate START, conversationId:', conversationId, 'ttlMinutes:', ttlMinutes);
    setLoading(true);
    setError(null);
    try {
      const token = await h5API.generateToken(conversationId, ttlMinutes);
      setGeneratedToken(token);
      await loadTokens();
    } catch (err) {
      console.error('[H5AccessPanel] handleGenerate FAILED:', err);
      setError(String(err));
    } finally {
      setLoading(false);
      console.log('[H5AccessPanel] handleGenerate END');
    }
  };

  const handleRevoke = async (tokenId: string) => {
    console.log('[H5AccessPanel] handleRevoke, tokenId:', tokenId);
    try {
      await h5API.revokeToken(tokenId);
      console.log('[H5AccessPanel] handleRevoke SUCCESS');
      if (generatedToken?.id === tokenId) {
        setGeneratedToken(null);
      }
      await loadTokens();
    } catch (err) {
      console.error('[H5AccessPanel] handleRevoke FAILED:', err);
    }
  };

  const handleCleanup = async () => {
    console.log('[H5AccessPanel] handleCleanup START');
    try {
      await h5API.cleanupExpiredTokens();
      console.log('[H5AccessPanel] handleCleanup SUCCESS');
      await loadTokens();
    } catch (err) {
      console.error('[H5AccessPanel] handleCleanup FAILED:', err);
    }
  };

  const getAccessUrl = (token: string) =>
    `${bridgeOrigin()}/api/h5/access/${token}`;

  const formatTimeLeft = (expiresAt: string): string => {
    const expires = new Date(expiresAt).getTime();
    const diff = expires - now;
    if (diff <= 0) return t('h5.expired');
    const hours = Math.floor(diff / 3600000);
    const minutes = Math.floor((diff % 3600000) / 60000);
    const seconds = Math.floor((diff % 60000) / 1000);
    if (hours > 0) {
      return `${hours}h ${minutes}m ${seconds}s`;
    }
    if (minutes > 0) {
      return `${minutes}m ${seconds}s`;
    }
    return `${seconds}s`;
  };

  const isTokenExpired = (expiresAt: string): boolean => {
    return new Date(expiresAt).getTime() <= now;
  };

  const handleCopyUrl = async (url: string) => {
    if (await copyToClipboard(url)) {
      setCopiedUrl(true);
      setTimeout(() => setCopiedUrl(false), 2000);
    }
  };

  const activeTokens = tokens.filter(
    (t) => !t.is_revoked && !isTokenExpired(t.expires_at)
  );
  const expiredTokens = tokens.filter(
    (t) => t.is_revoked || isTokenExpired(t.expires_at)
  );

  return (
    <Modal isOpen onClose={onClose} title={t('h5.remoteAccess')} description={t('h5.subtitle')}>
      <div className="space-y-5">
              <div>
                <label className="block text-[12px] text-deepseek-secondary mb-2">
                  {t('h5.expiryTime')}
                </label>
                <div className="flex items-center gap-3">
                  <select
                    value={ttlMinutes}
                    onChange={(e) => setTtlMinutes(Number(e.target.value))}
                    className="flex-1 px-3 py-2 bg-deepseek-input border border-deepseek-border rounded-lg text-deepseek-text text-[13px] focus:outline-none focus:border-blue-500"
                  >
                    {EXPIRY_OPTIONS.map((opt) => (
                      <option key={opt.value} value={opt.value}>
                        {t(opt.key, { n: opt.n })}
                      </option>
                    ))}
                  </select>
                  <button
                    onClick={handleGenerate}
                    disabled={loading}
                    className="px-5 py-2 rounded-lg text-[13px] font-medium bg-blue-500 text-white hover:bg-blue-600 disabled:opacity-50 disabled:cursor-not-allowed transition-colors"
                  >
                    {loading ? t('h5.generating') : t('h5.generate')}
                  </button>
                </div>
              </div>

              {error && (
                <div className="p-3 rounded-lg bg-red-500/10 border border-red-500/20 text-red-400 text-[13px]">
                  {error}
                </div>
              )}

              {generatedToken && !isTokenExpired(generatedToken.expires_at) && !generatedToken.is_revoked && (
                <div className="p-4 rounded-xl bg-deepseek-input border border-blue-500/20 space-y-4">
                  <div className="flex items-center justify-between">
                    <h4 className="text-[14px] font-medium text-deepseek-text">
                      {t('h5.accessLink')}
                    </h4>
                    <div className="flex items-center gap-1.5">
                      <span className="text-[11px] text-green-400 flex items-center gap-1">
                        <span className="w-1.5 h-1.5 rounded-full bg-green-400 animate-pulse" />
                        {t('h5.active')}
                      </span>
                    </div>
                  </div>

                  <div className="flex justify-center py-2">
                    <QRCode text={getAccessUrl(generatedToken.token)} size={180} />
                  </div>

                  <div className="flex items-center gap-2">
                    <code className="flex-1 px-3 py-2 bg-deepseek-bg border border-deepseek-border rounded-lg text-[12px] text-deepseek-secondary truncate font-mono">
                      {getAccessUrl(generatedToken.token)}
                    </code>
                    <button
                      onClick={() => handleCopyUrl(getAccessUrl(generatedToken.token))}
                      className={`px-3 py-2 rounded-lg text-[12px] font-medium transition-colors shrink-0 ${
                        copiedUrl
                          ? 'bg-green-500/20 text-green-400 border border-green-500/30'
                          : 'bg-blue-500/20 text-blue-400 border border-blue-500/30 hover:bg-blue-500/30'
                      }`}
                    >
                      {t(copiedUrl ? 'h5.copied' : 'h5.copy')}
                    </button>
                  </div>

                  <div className="flex items-center justify-between pt-2 border-t border-deepseek-border">
                    <div className="flex items-center gap-3">
                      <span className="text-[12px] text-deepseek-secondary">
                        {t('h5.expiresIn')}:
                      </span>
                      <span
                        className={`text-[13px] font-mono font-medium ${
                          new Date(generatedToken.expires_at).getTime() - now < 300000
                            ? 'text-red-400'
                            : 'text-green-400'
                        }`}
                      >
                        {formatTimeLeft(generatedToken.expires_at)}
                      </span>
                    </div>
                    <button
                      onClick={() => handleRevoke(generatedToken.id)}
                      className="px-3 py-1.5 rounded-lg text-[12px] text-red-400 border border-red-500/20 bg-red-500/10 hover:bg-red-500/20 transition-colors"
                    >
                      {t('h5.revoke')}
                    </button>
                  </div>
                </div>
              )}

              {tokens.length > 0 && (
                <div>
                  <div className="flex items-center justify-between mb-3">
                    <h4 className="text-[14px] font-medium text-deepseek-text">
                      {t('h5.activeTokens')} ({activeTokens.length})
                    </h4>
                    {expiredTokens.length > 0 && (
                      <button
                        onClick={handleCleanup}
                        className="px-3 py-1 rounded-lg text-[12px] text-deepseek-secondary border border-deepseek-border hover:bg-deepseek-hover transition-colors"
                      >
                        {t('h5.clearExpired', { n: expiredTokens.length })}
                      </button>
                    )}
                  </div>

                  <div className="space-y-2">
                    {tokens
                      .filter((t) => !t.is_revoked && !isTokenExpired(t.expires_at))
                      .map((token) => (
                        <div
                          key={token.id}
                          className="flex items-center justify-between p-3 rounded-lg border border-deepseek-border bg-deepseek-input"
                        >
                          <div className="flex-1 min-w-0">
                            <div className="flex items-center gap-2">
                              <span className="w-1.5 h-1.5 rounded-full bg-green-400" />
                              <span className="text-[12px] text-deepseek-secondary truncate font-mono">
                                {token.token.substring(0, 16)}...
                              </span>
                            </div>
                            <div className="flex items-center gap-3 mt-1 ml-3.5">
                              <span className="text-[11px] text-green-400 font-medium">
                                {formatTimeLeft(token.expires_at)}
                              </span>
                              {token.used_at && (
                                <span className="text-[11px] text-deepseek-secondary">
                                  {t('h5.lastUsed')}: {new Date(token.used_at).toLocaleTimeString()}
                                </span>
                              )}
                            </div>
                          </div>
                          <div className="flex items-center gap-2 ml-3 shrink-0">
                            <button
                              onClick={() => handleCopyUrl(getAccessUrl(token.token))}
                              className="px-2.5 py-1.5 rounded-lg text-[11px] text-blue-400 border border-blue-500/20 bg-blue-500/10 hover:bg-blue-500/20 transition-colors"
                            >
                              {t('h5.copyLink')}
                            </button>
                            <button
                              onClick={() => handleRevoke(token.id)}
                              className="px-2.5 py-1.5 rounded-lg text-[11px] text-red-400 border border-red-500/20 bg-red-500/10 hover:bg-red-500/20 transition-colors"
                            >
                              {t('h5.revoke')}
                            </button>
                          </div>
                        </div>
                      ))}
                  </div>
                </div>
              )}

              {tokens.length === 0 && !generatedToken && (
                <div className="py-8 text-center">
                  <svg
                    className="mx-auto mb-3 text-deepseek-secondary opacity-40"
                    width="48"
                    height="48"
                    viewBox="0 0 24 24"
                    fill="none"
                    stroke="currentColor"
                    strokeWidth="1.5"
                    strokeLinecap="round"
                    strokeLinejoin="round"
                  >
                    <path d="M18 10l-4-4M8 14l-4 4M21 12a9 9 0 11-18 0 9 9 0 0118 0z" />
                    <path d="M12 7v3l2 2" />
                  </svg>
                  <p className="text-[13px] text-deepseek-secondary">
                    {t('h5.noTokens')}
                  </p>
                  <p className="text-[12px] text-deepseek-secondary mt-1 opacity-60">
                    {t('h5.noTokensHint')}
                  </p>
                </div>
              )}
      </div>
    </Modal>
  );
};

export default H5AccessPanel;
