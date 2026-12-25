import antfu from '@antfu/eslint-config'
import betterTailwindcss from 'eslint-plugin-better-tailwindcss'

// 规则参考 hono-react：单引号、无分号、文件名 kebab-case，导入按 内置 → 外部 → 内部(@/) → 相对 分组
const config: ReturnType<typeof antfu> = antfu({
  typescript: true,
  react: true,
  formatters: true,
  ignores: [
    'dist',
    'build',
    '.mygo',
    '.agents',
    '.claude',
    '**/*.md',
    '*.png',
    '*.svg',
    // coss ui 组件由 `bun run update-cossui` 逐字同步，不参与 lint
    'src/components/ui/**',
    'src/hooks/use-media-query.ts',
    'src/hooks/use-composer-editor.ts',
    'src/lib/composer-*.ts',
    'src/lib/utils.ts',
    // `mygo generate` 生成
    'src/mygo.ts',
  ],

  stylistic: {
    indent: 2,
    quotes: 'single',
    semi: false,
  },

  rules: {
    'unicorn/filename-case': [
      'error',
      { case: 'kebabCase' },
    ],
    'ts/ban-ts-comment': 'off',
    'no-console': 'off',
    'node/prefer-global/process': 'off',
    'unused-imports/no-unused-vars': 'warn',
    'style/comma-dangle': ['error', 'always-multiline'],
    'style/brace-style': [
      'error',
      '1tbs',
      { allowSingleLine: true },
    ],
    'style/arrow-parens': ['error', 'as-needed'],
    'ts/explicit-function-return-type': 'off',
    'ts/no-explicit-any': 'off',
    'antfu/no-top-level-await': 'off',
    'e18e/prefer-static-regex': 'off',
    'perfectionist/sort-imports': [
      'error',
      {
        groups: [
          'builtin',
          'external',
          'internal',
          'parent',
          'sibling',
          'index',
        ],
        internalPattern: ['^@/', '^~/'],
      },
    ],
  },
}, {
  // Tailwind 类名检查：与编辑器中 Tailwind CSS IntelliSense 的提示对齐，让 CLI 也能发现
  files: ['src/**/*.{ts,tsx}'],
  plugins: { 'better-tailwindcss': betterTailwindcss },
  settings: {
    'better-tailwindcss': { entryPoint: 'src/index.css' },
  },
  rules: {
    ...betterTailwindcss.configs['correctness-error']!.rules,
    'better-tailwindcss/no-duplicate-classes': 'error',
    'better-tailwindcss/no-deprecated-classes': 'error',
    'better-tailwindcss/enforce-canonical-classes': 'error',
  },
}, {
  // 入口文件只负责挂载，不导出组件
  files: ['src/main.tsx'],
  rules: { 'react-refresh/only-export-components': 'off' },
})

export default config
