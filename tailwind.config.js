// Theme colors are CSS variables (see src/index.css). Wrapping them lets opacity
// modifiers such as `bg-deepseek-hover/50` or `ring-accent/30` work: Tailwind
// passes the opacity and the color is mixed with transparent.
const token = (name) => ({ opacityValue }) =>
  opacityValue === undefined || opacityValue === '1'
    ? `var(${name})`
    : `color-mix(in srgb, var(${name}) calc(${opacityValue} * 100%), transparent)`;

/** @type {import('tailwindcss').Config} */
export default {
  darkMode: 'class',
  content: ['./index.html', './src/**/*.{js,ts,jsx,tsx}'],
  theme: {
    extend: {
      colors: {
        deepseek: {
          bg: token('--bg-deepseek-main'),
          sidebar: token('--bg-deepseek-sidebar'),
          border: token('--border-deepseek'),
          text: token('--text-deepseek-main'),
          textSecondary: token('--text-deepseek-secondary'),
          accent: token('--bg-deepseek-accent'),
          hover: token('--bg-deepseek-hover'),
          btnHover: token('--bg-deepseek-btn-hover'),
          // Components write the kebab-case class (bg-deepseek-btn-hover).
          'btn-hover': token('--bg-deepseek-btn-hover'),
          input: token('--bg-deepseek-input'),
          avatar: token('--bg-deepseek-avatar'),
          avatarText: token('--text-deepseek-avatar'),
          tooltipBg: token('--bg-tooltip'),
          tooltipText: token('--text-tooltip'),
          navActive: token('--text-nav-active'),
          navDisabled: token('--text-nav-disabled'),
          subtle: token('--bg-subtle'),
          borderStrong: token('--border-strong'),
          textTertiary: token('--text-tertiary'),
          // Aliases that components already use.
          surface: token('--bg-deepseek-input'),
          bgSecondary: token('--bg-subtle'),
          secondary: token('--text-deepseek-secondary'),
          primary: token('--text-deepseek-main'),
          textPrimary: token('--text-deepseek-main'),
          main: token('--text-deepseek-main'),
          'model-body': token('--text-deepseek-model-body'),
        },
        // Brand and status colors. Use these instead of hex values in components.
        accent: {
          DEFAULT: token('--bg-deepseek-accent'),
          hover: token('--accent-hover'),
          active: token('--accent-active'),
          subtle: token('--accent-subtle'),
          'subtle-hover': token('--accent-subtle-hover'),
          text: token('--accent-text'),
          on: token('--on-accent'),
        },
        success: { DEFAULT: token('--success'), subtle: token('--success-subtle') },
        warning: { DEFAULT: token('--warning'), subtle: token('--warning-subtle') },
        danger: { DEFAULT: token('--danger'), hover: token('--danger-hover'), subtle: token('--danger-subtle') },
      },
      borderRadius: {
        xs: 'var(--radius-xs)',
      },
      boxShadow: {
        xs: 'var(--shadow-xs)',
        'elev-sm': 'var(--shadow-sm)',
        'elev-md': 'var(--shadow-md)',
        'elev-lg': 'var(--shadow-lg)',
        'elev-xl': 'var(--shadow-xl)',
        focus: '0 0 0 3px var(--focus-ring)',
      },
      fontFamily: {
        sans: ['var(--font-ui)'],
        mono: ['var(--font-mono)'],
        serif: ['Source Serif 4 Variable', 'Source Serif 4', 'Georgia', 'serif'],
        system: ['system-ui', '-apple-system', 'BlinkMacSystemFont', '"Segoe UI"', 'Roboto', 'Oxygen', 'Ubuntu', 'Cantarell', '"Open Sans"', '"Helvetica Neue"', 'sans-serif'],
      }
    }
  },
  plugins: [],
}
