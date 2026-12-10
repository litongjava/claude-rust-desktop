import { useI18n } from '../../hooks/useI18n';
import React, { useEffect, useState } from 'react';
import { useNavigate, useLocation, Outlet } from 'react-router-dom';
import { getUserProfile } from '../../api';
import { LayoutDashboard, Key, Users, ArrowLeft, Package, Ticket, Cpu, Bell } from 'lucide-react';

const NAV = [
  { path: '/admin', labelKey: 'adminPages.dashboard.title', icon: LayoutDashboard },
  { path: '/admin/keys', labelKey: 'adminPages.keyPool.title', icon: Key },
  { path: '/admin/models', labelKey: 'models.title', icon: Cpu },
  { path: '/admin/users', labelKey: 'admin.users', icon: Users },
  { path: '/admin/announcements', labelKey: 'adminPages.announcements.title', icon: Bell },
  { path: '/admin/plans', labelKey: 'admin.plans', icon: Package },
  { path: '/admin/redemption', labelKey: 'adminPages.redemption.title', icon: Ticket },
];

export default function AdminLayout() {
  const { t } = useI18n();
  const navigate = useNavigate();
  const location = useLocation();
  const [authorized, setAuthorized] = useState<boolean | null>(null);

  useEffect(() => {
    getUserProfile().then((u: any) => {
      if (u.role === 'admin' || u.role === 'superadmin') setAuthorized(true);
      else { setAuthorized(false); navigate('/'); }
    }).catch(() => { setAuthorized(false); navigate('/login'); });
  }, []);

  if (authorized === null) return <div className="flex items-center justify-center h-screen text-deepseek-textSecondary">{t('adminPages.layout.checking')}</div>;
  if (!authorized) return null;

  return (
    <div className="flex h-screen bg-deepseek-bg">
      <aside className="w-56 surface-card border-r border-deepseek-border flex flex-col">
        <div className="p-4 border-b border-deepseek-border">
          <h1 className="text-lg font-semibold text-deepseek-text">{t('adminPages.layout.title')}</h1>
        </div>
        <nav className="flex-1 py-2">
          {NAV.map(item => {
            const active = item.path === '/admin'
              ? location.pathname === '/admin'
              : location.pathname.startsWith(item.path);
            return (
              <button
                key={item.path}
                onClick={() => navigate(item.path)}
                className={`w-full flex items-center gap-3 px-4 py-2.5 text-sm transition-colors ${
                  active ? 'bg-blue-50 text-blue-600 font-medium' : 'text-deepseek-textSecondary hover:bg-deepseek-hover'
                }`}
              >
                <item.icon size={18} />
                {t(item.labelKey)}
              </button>
            );
          })}
        </nav>
        <div className="p-3 border-t border-deepseek-border">
          <button
            onClick={() => navigate('/')}
            className="btn btn-secondary w-full gap-2"
          >
            <ArrowLeft size={16} />
            {t('adminPages.layout.home')}
          </button>
        </div>
      </aside>
      <main className="flex-1 overflow-auto">
        <Outlet />
      </main>
    </div>
  );
}
