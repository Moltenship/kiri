import cargo from '../../Cargo.toml?raw'

export const VERSION = cargo.match(/^version = "(.+)"/m)![1]
export const GITHUB = 'https://github.com/Moltenship/kiri'
export const RELEASES = `${GITHUB}/releases`
export const DMG = `${RELEASES}/latest/download/Kiri.dmg`
export const SETUP = `${RELEASES}/latest/download/Kiri-Setup.exe`
export const TARBALL = `${RELEASES}/latest/download/Kiri-linux-x64.tar.gz`
