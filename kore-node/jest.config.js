module.exports = {
  preset: 'ts-jest',
  testEnvironment: 'node',
  testMatch: ['<rootDir>/*.test.ts', '<rootDir>/*.test.js'],
  testPathIgnorePatterns: ['/node_modules/'],
};
