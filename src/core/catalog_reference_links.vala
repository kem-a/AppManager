namespace AppManager.Core {
    public class CatalogReferenceLink : Object {
        public string title { get; construct; }
        public string url { get; construct; }
        public string blurb { get; construct; }
        public bool searched { get; construct; }

        public CatalogReferenceLink(string title, string url, string blurb, bool searched) {
            Object(title: title, url: url, blurb: blurb, searched: searched);
        }
    }

    public class CatalogReferenceLinks : Object {
        // Storefronts, package managers, and submission pages, A–Z by title.
        // `searched` marks the ones this app queries; the menu lists those only.
        public static CatalogReferenceLink[] all() {
            return {
                new CatalogReferenceLink(
                    "AM",
                    "https://github.com/ivan-hc/AM",
                    "AppImage package manager. Searched from its architecture AppImage list.",
                    true
                ),
                new CatalogReferenceLink(
                    "Anylinux AppImages",
                    "https://pkgforge-dev.github.io/Anylinux-AppImages/",
                    "pkgforge AppImages. Searched from the Anylinux metadata catalog.",
                    true
                ),
                new CatalogReferenceLink(
                    "Anylinux metadata",
                    "https://pkgforge-dev.github.io/Anylinux-Metadata/",
                    "AppStream catalog used to browse Anylinux downloads.",
                    true
                ),
                new CatalogReferenceLink(
                    "Anylinux repository",
                    "https://github.com/pkgforge-dev/Anylinux-AppImages",
                    "Source repository for the Anylinux AppImage builds.",
                    false
                ),
                new CatalogReferenceLink(
                    "AppHub",
                    "https://xlc-dev.github.io/apphub/",
                    "Static AppImage store. Searched from the AppHub API, then downloaded from each release.",
                    true
                ),
                new CatalogReferenceLink(
                    "AppImage Catalog",
                    "https://appimage.github.io/",
                    "Official catalog. Searched from feed.json.",
                    true
                ),
                new CatalogReferenceLink(
                    "AppImage catalog repository",
                    "https://github.com/AppImage/appimage.github.io",
                    "Data files behind appimage.github.io.",
                    false
                ),
                new CatalogReferenceLink(
                    "AppImageHub",
                    "https://www.appimagehub.com/",
                    "OCS store. Searched through api.appimagehub.com.",
                    true
                ),
                new CatalogReferenceLink(
                    "AppImagePool",
                    "https://github.com/prateekmedia/appimagepool",
                    "Another AppImageHub client. This app talks to that catalog directly.",
                    false
                ),
                new CatalogReferenceLink(
                    "AppManager",
                    "https://github.com/kem-a/AppManager",
                    "Referenced by the idea note and by ApkManager.",
                    false
                ),
                new CatalogReferenceLink(
                    "ArtCraft apps",
                    "https://getartcraft.com/apps",
                    "Listed in the idea note. No stable catalog API, so it stays a link.",
                    false
                ),
                new CatalogReferenceLink(
                    "FUSE",
                    "https://github.com/AppImage/appimagekit/wiki/fuse",
                    "Many AppImages need FUSE in order to run.",
                    false
                ),
                new CatalogReferenceLink(
                    "New catalog data file",
                    "https://github.com/AppImage/appimage.github.io/new/master/data",
                    "GitHub form for a new catalog entry.",
                    false
                ),
                new CatalogReferenceLink(
                    "Portable Linux Apps",
                    "https://portable-linux-apps.github.io/en/apps.html",
                    "Public catalog of the AM database. Searched from apps.json.",
                    true
                ),
                new CatalogReferenceLink(
                    "storytold",
                    "https://github.com/storytold",
                    "Listed in the idea note.",
                    false
                ),
                new CatalogReferenceLink(
                    "Submit an AppImage",
                    "https://github.com/AppImage/appimage.github.io#how-to-submit-appimages-to-the-catalog",
                    "How to add an application to the official catalog.",
                    false
                ),
                new CatalogReferenceLink(
                    "Zap",
                    "https://github.com/srevinsaju/zap",
                    "AppImage package manager. Searched from the get-appimage index.",
                    true
                )
            };
        }
    }
}
