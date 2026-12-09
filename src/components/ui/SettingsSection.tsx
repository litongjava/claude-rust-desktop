import React from 'react';

/** A titled card that groups related settings rows. */
export function SettingsSection({ title, description, actions, children, className = '' }: {
  title?: React.ReactNode;
  description?: React.ReactNode;
  actions?: React.ReactNode;
  children: React.ReactNode;
  className?: string;
}) {
  return (
    <section className={`mb-6 ${className}`}>
      {(title || actions) && (
        <div className="mb-2 flex items-end justify-between gap-4 px-1">
          <div className="min-w-0">
            {title && <h3 className="text-[14px] font-semibold text-deepseek-text">{title}</h3>}
            {description && <p className="mt-0.5 text-[12px] text-deepseek-textSecondary">{description}</p>}
          </div>
          {actions && <div className="shrink-0">{actions}</div>}
        </div>
      )}
      <div className="surface-card divide-y divide-deepseek-border">{children}</div>
    </section>
  );
}

/** One setting: label and help text on the left, its control on the right. */
export function SettingsRow({ label, description, children, stacked = false, htmlFor }: {
  label: React.ReactNode;
  description?: React.ReactNode;
  children?: React.ReactNode;
  /** Put the control below the label (for wide controls such as grids). */
  stacked?: boolean;
  htmlFor?: string;
}) {
  const text = (
    <div className="min-w-0">
      {htmlFor
        ? <label htmlFor={htmlFor} className="block text-[13px] font-medium text-deepseek-text">{label}</label>
        : <div className="text-[13px] font-medium text-deepseek-text">{label}</div>}
      {description && <p className="mt-0.5 text-[12px] leading-[18px] text-deepseek-textSecondary">{description}</p>}
    </div>
  );
  if (stacked) return <div className="px-4 py-3.5">{text}{children && <div className="mt-3">{children}</div>}</div>;
  return (
    <div className="flex items-center justify-between gap-6 px-4 py-3.5">
      {text}
      {children && <div className="shrink-0">{children}</div>}
    </div>
  );
}
