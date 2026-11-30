import eslint from "@eslint/js";
import { defineConfig, globalIgnores } from "eslint/config";
import tseslint from "typescript-eslint";

export default defineConfig(
    globalIgnores([
        // Agent scratch worktrees. Git ignores them; eslint walks them anyway,
        // and a checkout of an unrelated commit lints as 699 errors nobody owns.
        "**/.claude/**",
        "**/.build/**",
        "**/.gradle/**",
        "**/.tools/**",
        "**/build/**",
        "**/coverage/**",
        "**/dist/**",
        "**/generated/**",
        "**/node_modules/**",
        "**/target/**"
    ]),
    eslint.configs.recommended,
    tseslint.configs.recommendedTypeChecked,
    {
        files: ["**/*.{js,mjs,cjs}"],
        extends: [tseslint.configs.disableTypeChecked]
    },
    {
        files: ["packages/es-markdown-core/src/**/*.ts"],
        languageOptions: {
            globals: {
                URL: "readonly",
                WebAssembly: "readonly",
                TextDecoder: "readonly",
                TextEncoder: "readonly",
                fetch: "readonly"
            }
        }
    },
    {
        files: ["packages/es-markdown-core/{scripts,tests}/**/*.{js,mjs}"],
        languageOptions: {
            globals: {
                Buffer: "readonly",
                URL: "readonly",
                clearTimeout: "readonly",
                console: "readonly",
                process: "readonly",
                setTimeout: "readonly"
            }
        }
    },
    {
        files: ["scripts/**/*.{js,mjs,cjs}"],
        languageOptions: {
            globals: {
                URL: "readonly",
                console: "readonly",
                process: "readonly"
            }
        }
    },
    {
        files: ["packages/es-markdown-core/tests/types/**/*.ts"],
        extends: [tseslint.configs.disableTypeChecked]
    },
    {
        files: ["**/*.{ts,tsx,mts,cts}"],
        languageOptions: {
            parserOptions: {
                projectService: true,
                tsconfigRootDir: import.meta.dirname
            }
        }
    }
);
