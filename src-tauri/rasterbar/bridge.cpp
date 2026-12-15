// The worker owns one session and one torrent. Only bounded copies cross this ABI.
#include <libtorrent/session.hpp>
#include <libtorrent/alert_types.hpp>
#include <libtorrent/extensions.hpp>
#include <libtorrent/extensions/ut_metadata.hpp>
#include <libtorrent/peer_request.hpp>
#include <libtorrent/peer_info.hpp>
#include <libtorrent/load_torrent.hpp>
#include <libtorrent/posix_disk_io.hpp>
#include <libtorrent/session_stats.hpp>
#include <libtorrent/torrent_status.hpp>
#include <algorithm>
#include <cstring>
#include <memory>
#include <string>
#include <vector>
namespace lt = libtorrent;
namespace {
thread_local std::string last_error;
template <class F> int checked(F f) noexcept {
    try {
        f();
        return 0;
    } catch (std::exception const &e) {
        last_error = e.what();
    } catch (...) {
        last_error = "Unknown Rasterbar error";
    }
    return -1;
}
using Metadata = std::shared_ptr<const lt::torrent_info>;
using Pieces = std::shared_ptr<const std::vector<bool>>;
struct PeerPolicy final : lt::peer_plugin {
    Pieces allowed;
    explicit PeerPolicy(Pieces p) : allowed(std::move(p)) {}
    bool on_request(lt::peer_request const &r) override {
        int i = static_cast<int>(r.piece);
        // Consuming a request prevents the default handler from serving its bytes.
        return !allowed || i < 0 || size_t(i) >= allowed->size() || !(*allowed)[i];
    }
};
struct TorrentPolicy final : lt::torrent_plugin {
    Pieces allowed;
    explicit TorrentPolicy(Pieces p) : allowed(std::move(p)) {}
    std::shared_ptr<lt::peer_plugin> new_connection(lt::peer_connection_handle const &) override {
        return std::make_shared<PeerPolicy>(allowed);
    }
};
struct Worker {
    std::unique_ptr<lt::session> session;
    lt::torrent_handle handle;
    std::int64_t attempts = 0;
    std::int64_t connected = 0;
    std::vector<lt::tcp::endpoint> sources;
};
struct Stats {
    std::int64_t done, total, rate, attempts, connected, uploaded;
    int complete, metadata, port;
};
void policy(lt::add_torrent_params &p, Pieces allowed) {
    p.flags &= ~(lt::torrent_flags::paused | lt::torrent_flags::auto_managed);
    p.flags |= lt::torrent_flags::disable_lsd | lt::torrent_flags::disable_pex;
    p.extensions.push_back([allowed](lt::torrent_handle const &, lt::client_data_t) {
        return std::make_shared<TorrentPolicy>(allowed);
    });
}
} // namespace
extern "C" char const *rb_error() noexcept { return last_error.c_str(); }
extern "C" int rb_open(char const *device, char const *nodes, Worker **out) noexcept {
    return checked([&] {
        if (!*device || std::strpbrk(device, ",:") ||
            std::strspn(device, "0123456789.") == std::strlen(device))
            throw std::runtime_error("Invalid VPN interface");
        using S = lt::settings_pack;
        S s;
        s.set_str(S::listen_interfaces, std::string(device) + ":0");
        s.set_str(S::outgoing_interfaces, device);
        s.set_str(S::dht_bootstrap_nodes, nodes);
        s.set_bool(S::enable_dht, *nodes != 0);
        for (auto flag : {S::enable_upnp, S::enable_natpmp, S::enable_lsd, S::enable_ip_notifier,
                          S::listen_system_port_fallback})
            s.set_bool(flag, false);
        s.set_int(S::max_metadata_size, 16 * 1024 * 1024);
        s.set_int(S::connections_limit, 64);
        s.set_int(S::alert_mask,
                  static_cast<unsigned>(lt::alert_category::error | lt::alert_category::stats |
                                        lt::alert_category::connect));
        lt::session_params params(s, {});
        params.disk_io_constructor = lt::posix_disk_io_constructor;
        auto w = std::make_unique<Worker>();
        w->session = std::make_unique<lt::session>(std::move(params));
        w->session->add_extension(&lt::create_ut_metadata_plugin);
        *out = w.release();
    });
}
extern "C" void rb_close(Worker *w) noexcept { delete w; }
extern "C" int rb_parse(char const *data, int len, Metadata **out) noexcept {
    return checked([&] {
        auto info = lt::load_torrent_buffer({data, len}).ti;
        if (!info)
            throw std::runtime_error("Missing torrent metadata");
        *out = new Metadata(std::move(info));
    });
}
extern "C" void rb_free_meta(Metadata *m) noexcept { delete m; }
extern "C" int rb_info(Metadata const *m, unsigned char *hash, int *count, int *piece_len,
                       char const **info, int *len) noexcept {
    return checked([&] {
        auto const &ti = **m;
        if (!ti.info_hashes().has_v1())
            throw std::runtime_error("Missing v1 info hash");
        std::memcpy(hash, ti.info_hashes().v1.data(), 20);
        *count = ti.num_files();
        *piece_len = ti.piece_length();
        auto span = ti.info_section();
        *info = span.data();
        *len = int(span.size());
    });
}
extern "C" int rb_file(Metadata const *m, int idx, char *path, int cap, std::int64_t *size,
                       int *flags) noexcept {
    return checked([&] {
        auto const &fs = (*m)->layout();
        lt::file_index_t i(idx);
        auto name = fs.file_path(i);
        if (name.size() >= size_t(cap) || name.find('\0') != std::string::npos)
            throw std::runtime_error("Invalid torrent file name");
        std::memcpy(path, name.c_str(), name.size() + 1);
        *size = fs.file_size(i);
        auto f = fs.file_flags(i);
        *flags = (fs.pad_file_at(i) ? 1 : 0) | ((f & fs.flag_executable) ? 2 : 0) |
                 ((f & fs.flag_symlink) ? 4 : 0);
    });
}
extern "C" int rb_magnet(Worker *w, unsigned char const *hash, char const *dir) noexcept {
    return checked([&] {
        lt::add_torrent_params p;
        p.info_hashes = lt::info_hash_t(lt::sha1_hash(reinterpret_cast<char const *>(hash)));
        p.save_path = dir;
        p.flags |= lt::torrent_flags::upload_mode | lt::torrent_flags::default_dont_download;
        policy(p, nullptr);
        w->handle = w->session->add_torrent(std::move(p));
    });
}
extern "C" int rb_get_meta(Worker *w, Metadata **out) noexcept {
    return checked([&] {
        auto m = w->handle.torrent_file();
        if (m)
            *out = new Metadata(std::move(m));
    });
}
extern "C" int rb_transfer(Worker *w, Metadata const *m, char const *dir,
                           unsigned char const *selected, int count, bool seed,
                           char const *const *sources) noexcept {
    return checked([&] {
        auto const &ti = **m;
        auto const &fs = ti.layout();
        if (count != fs.num_files())
            throw std::runtime_error("Invalid file selection");
        // Construct fresh parameters from only the hash-verified info dictionary.
        // Tracker URLs, web seeds, resume data and peer lists are never inherited.
        auto raw = ti.info_section();
        std::string b = "d4:info";
        b.append(raw.data(), raw.size());
        b += "e";
        auto p = lt::load_torrent_buffer({b.data(), std::ptrdiff_t(b.size())});
        p.save_path = dir;
        auto allowed = std::make_shared<std::vector<bool>>(ti.num_pieces(), false);
        p.piece_priorities.assign(ti.num_pieces(), lt::dont_download);
        for (int i = 0; i < count; ++i) {
            lt::file_index_t idx(i);
            p.renamed_files[idx] =
                (seed && sources && sources[i]) ? sources[i] : "file-" + std::to_string(i);
            if (!selected[i] || !fs.file_size(idx))
                continue;
            auto first = fs.file_offset(idx) / ti.piece_length();
            auto last = (fs.file_offset(idx) + fs.file_size(idx) - 1) / ti.piece_length();
            for (auto j = first; j <= last; ++j) {
                (*allowed)[j] = true;
                p.piece_priorities[j] = lt::default_priority;
            }
        }
        if (seed)
            p.flags |= lt::torrent_flags::upload_mode;
        policy(p, seed ? allowed : nullptr);
        w->handle = w->session->add_torrent(std::move(p));
    });
}
extern "C" int rb_peer(Worker *w, char const *ip, int port) noexcept {
    return checked(
        [&] { w->handle.connect_peer({lt::make_address(ip), static_cast<unsigned short>(port)}); });
}
extern "C" int rb_pause(Worker *w, bool pause) noexcept {
    return checked([&] {
        if (pause)
            w->handle.pause();
        else
            w->handle.resume();
    });
}
extern "C" int rb_stats(Worker *w, Stats *out) noexcept {
    return checked([&] {
        static int const attempts = lt::find_metric_idx("peer.connection_attempts");
        std::vector<lt::alert *> alerts;
        w->session->pop_alerts(&alerts);
        for (auto a : alerts) {
            if (auto err = lt::alert_cast<lt::torrent_error_alert>(a))
                throw std::runtime_error(err->error.message());
            if (auto c = lt::alert_cast<lt::peer_connect_alert>(a);
                c && c->direction == lt::peer_connect_alert::direction_t::out) {
                ++w->connected;
                if (w->sources.size() < 64 && std::find(w->sources.begin(), w->sources.end(),
                                                        c->endpoint) == w->sources.end())
                    w->sources.push_back(c->endpoint);
            }
            if (auto stat = lt::alert_cast<lt::session_stats_alert>(a)) {
                auto values = stat->counters();
                if (attempts >= 0)
                    w->attempts = values[attempts];
            }
        }
        w->session->post_session_stats();
        auto s = w->handle.status();
        if (s.errc)
            throw std::runtime_error(s.errc.message());
        *out = {s.total_wanted_done, s.total_wanted, s.download_payload_rate,
                w->attempts,         w->connected,   s.total_payload_upload,
                s.is_finished,       s.has_metadata, w->session->listen_port()};
    });
}
// Numeric endpoints only. A metadata session can hand its connected peers to
// the payload session without another DHT discovery round.
extern "C" int rb_peers(Worker *w, unsigned char *addresses, uint16_t *ports, int cap,
                        int *count) noexcept {
    return checked([&] {
        *count = 0;
        for (auto const &ep : w->sources) {
            if (*count == cap)
                break;
            if (!ep.address().is_v4() || ep.port() == 0)
                continue;
            auto bytes = ep.address().to_v4().to_bytes();
            std::memcpy(addresses + 4 * *count, bytes.data(), 4);
            ports[(*count)++] = ep.port();
        }
    });
}
