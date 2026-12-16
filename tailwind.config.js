/** @type {import('tailwindcss').Config} */
export default {
  content: ['./index.html', './src/**/*.{vue,js,ts,jsx,tsx}'],
  theme: {
    extend: {
      colors: {
        success: '#0F766E',
        'on-success': '#FFFFFF',
        'success-container': '#CCFBF1',
        'on-success-container': '#115E59',
        warning: '#B45309',
        'on-warning': '#FFFFFF',
        'warning-container': '#FEF3C7',
        'on-warning-container': '#78350F',

        'light-primary': '#0037B0',
        'light-on-primary': '#FFFFFF',
        'light-primary-container': '#1D4ED8',
        'light-on-primary-container': '#FFFFFF',
        'light-secondary': '#4D5B94',
        'light-on-secondary': '#FFFFFF',
        'light-secondary-container': '#EFEFFF',
        'light-on-secondary-container': '#1D2C63',
        'light-tertiary': '#7F2500',
        'light-on-tertiary': '#FFFFFF',
        'light-tertiary-container': '#FFEDE8',
        'light-on-tertiary-container': '#5C1900',
        'light-error': '#BA1A1A',
        'light-on-error': '#FFFFFF',
        'light-error-container': '#FFDAD6',
        'light-on-error-container': '#93000A',
        'light-background': '#F5F7FB',
        'light-on-background': '#1A1B23',
        'light-surface': '#FFFFFF',
        'light-surface-dim': '#E8ECF4',
        'light-surface-bright': '#FFFFFF',
        'light-surface-container-lowest': '#FFFFFF',
        'light-surface-container-low': '#F8F9FD',
        'light-surface-container': '#F1F3F9',
        'light-surface-container-high': '#E8EBF4',
        'light-surface-container-highest': '#E0E4F0',
        'light-on-surface': '#1A1B23',
        'light-surface-variant': '#E6E9F4',
        'light-on-surface-variant': '#434655',
        'light-outline': '#747686',
        'light-outline-variant': '#DCE0EC',
        'light-inverse-surface': '#1A1B23',
        'light-inverse-on-surface': '#F5F7FB',
        'light-inverse-primary': '#B7C4FF',
        'light-shadow': '#0F172A',
        'light-scrim': '#0F172A'
      },
      borderRadius: {
        sm: '8px',
        DEFAULT: '12px',
        md: '16px',
        lg: '20px',
        xl: '24px',
        full: '9999px'
      },
      // NOTE: the prototype's config *replaced* `spacing` wholesale, which
      // silently breaks every p-*, m-*, gap-*, w-*, h-* utility in Tailwind.
      // We extend instead, so both the design tokens and the defaults survive.
      spacing: {
        'gutter-xs': '4px',
        'gutter-sm': '8px',
        'gutter-md': '16px',
        'gutter-lg': '24px',
        'gutter-xl': '32px',
        section: '40px',
        'page-margin': '24px'
      },
      fontFamily: {
        display: ['Mulish', 'sans-serif'],
        headline: ['Mulish', 'sans-serif'],
        title: ['Mulish', 'sans-serif'],
        body: ['"Radio Canada Big"', 'sans-serif'],
        label: ['"Radio Canada Big"', 'sans-serif'],
        mono: ['"Spline Sans Mono"', 'monospace']
      },
      fontSize: {
        'display-lg': ['40px', { lineHeight: '48px', letterSpacing: '-0.5px', fontWeight: '700' }],
        'display-lg-mobile': ['30px', { lineHeight: '36px', letterSpacing: '-0.25px', fontWeight: '700' }],
        'headline-lg': ['28px', { lineHeight: '34px', letterSpacing: '-0.25px', fontWeight: '700' }],
        'headline-md': ['22px', { lineHeight: '28px', letterSpacing: '-0.15px', fontWeight: '700' }],
        'title-lg': ['18px', { lineHeight: '24px', letterSpacing: '0px', fontWeight: '600' }],
        'title-md': ['15px', { lineHeight: '22px', letterSpacing: '0px', fontWeight: '600' }],
        'body-lg': ['15px', { lineHeight: '22px', letterSpacing: '0px', fontWeight: '400' }],
        'body-md': ['14px', { lineHeight: '20px', letterSpacing: '0px', fontWeight: '400' }],
        'label-lg': ['13px', { lineHeight: '18px', letterSpacing: '0.1px', fontWeight: '600' }],
        'label-md': ['12px', { lineHeight: '16px', letterSpacing: '0.2px', fontWeight: '500' }],
        'label-sm': ['11px', { lineHeight: '14px', letterSpacing: '0.25px', fontWeight: '500' }],
        'mono-md': ['13px', { lineHeight: '18px', letterSpacing: '0px', fontWeight: '500' }],
        'mono-sm': ['11px', { lineHeight: '16px', letterSpacing: '0px', fontWeight: '400' }]
      },
      transitionDuration: {
        'state-change': '120ms',
        'surface-enter': '240ms',
        'surface-exit': '160ms'
      },
      transitionTimingFunction: {
        'state-change': 'ease-out',
        'surface-enter': 'cubic-bezier(0.2, 0, 0, 1)',
        'surface-exit': 'cubic-bezier(0.3, 0, 1, 1)'
      }
    }
  },
  plugins: []
}
