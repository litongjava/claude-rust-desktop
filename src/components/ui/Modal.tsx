import React, { useEffect, useCallback, useId, useRef } from 'react';
import { createPortal } from 'react-dom';
import { X } from 'lucide-react';

export interface ModalProps {
  isOpen: boolean;
  onClose: () => void;
  title?: string;
  /** Short supporting line under the title. */
  description?: React.ReactNode;
  children: React.ReactNode;
  /** Actions shown right-aligned in the footer bar. */
  footer?: React.ReactNode;
  className?: string;
  size?: 'sm' | 'md' | 'lg' | 'xl';
  closeOnOverlayClick?: boolean;
  showCloseButton?: boolean;
  /** Stacking class of the overlay; raise it for a modal opened from another dialog. */
  layerClassName?: string;
}

const sizeStyles: Record<string, string> = {
  sm: 'w-[420px]',
  md: 'w-[560px]',
  lg: 'w-[720px]',
  xl: 'w-[900px]',
};

const Modal: React.FC<ModalProps> = ({
  isOpen,
  onClose,
  title,
  description,
  children,
  footer,
  className = '',
  size = 'md',
  closeOnOverlayClick = true,
  showCloseButton = true,
  layerClassName = 'z-[100]',
}) => {
  const titleId = useId();
  const panelRef = useRef<HTMLDivElement>(null);
  const handleEscape = useCallback((e: KeyboardEvent) => {
    if (e.key === 'Escape') {
      onClose();
    }
  }, [onClose]);

  useEffect(() => {
    if (!isOpen) return;

    const previous = document.activeElement as HTMLElement | null;
    document.addEventListener('keydown', handleEscape);
    document.body.style.overflow = 'hidden';
    // Move focus into the dialog so keyboard users start inside it.
    panelRef.current?.focus();

    return () => {
      document.removeEventListener('keydown', handleEscape);
      document.body.style.overflow = '';
      previous?.focus?.();
    };
  }, [isOpen, handleEscape]);

  if (!isOpen) return null;

  return createPortal(
    <div
      className={`fixed inset-0 ${layerClassName} flex items-center justify-center bg-[var(--bg-overlay)] p-4 animate-fade-in`}
      data-modal-layer=""
      onClick={closeOnOverlayClick ? onClose : undefined}
      // React events bubble through the portal to the opener's handlers; Escape
      // closes only this modal, not a dialog underneath.
      onKeyDown={(e) => { if (e.key === 'Escape') { e.stopPropagation(); onClose(); } }}
    >
      <div
        ref={panelRef}
        role="dialog"
        aria-modal="true"
        aria-labelledby={title ? titleId : undefined}
        tabIndex={-1}
        className={`flex max-h-[85vh] max-w-full flex-col overflow-hidden rounded-xl border border-deepseek-border bg-deepseek-input shadow-elev-xl outline-none ${sizeStyles[size]} ${className}`}
        onClick={(e) => e.stopPropagation()}
      >
        {(title || showCloseButton) && (
          <div className="flex items-start justify-between gap-4 px-5 pt-4 pb-3">
            <div className="min-w-0">
              {title && <h2 id={titleId} className="text-[15px] font-semibold leading-6 text-deepseek-text">{title}</h2>}
              {description && <p className="mt-0.5 text-[13px] text-deepseek-textSecondary">{description}</p>}
            </div>
            {showCloseButton && (
              <button
                type="button"
                aria-label="Close"
                onClick={onClose}
                className="-mr-1.5 rounded-md p-1.5 text-deepseek-textTertiary transition-colors hover:bg-deepseek-hover hover:text-deepseek-text"
              >
                <X size={16} />
              </button>
            )}
          </div>
        )}

        <div className={`flex-1 overflow-y-auto px-5 pb-5 ${title || showCloseButton ? "" : "pt-5"}`}>
          {children}
        </div>

        {footer && (
          <div className="flex items-center justify-end gap-2 border-t border-deepseek-border bg-deepseek-subtle px-5 py-3">
            {footer}
          </div>
        )}
      </div>
    </div>,
    document.body
  );
};

export default React.memo(Modal);
