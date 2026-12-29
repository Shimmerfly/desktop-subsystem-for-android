import DsaSettingsCore
import SwiftUI

/// Under Google Play: microG in a section of its own, since it is no store but stands in for the
/// Google services apps are built on, and the alternative stores in the next, one row for each store with its plain name
/// (no logo, as each name is its owner's trademark), where it stands, and Install or Open.
/// Where the organization's policy does not allow the alternative stores and microG, no Install
/// button moves and the item says who decided it; a store already installed still opens.
struct StoresSection: View {
    @ObservedObject var vm: StoresViewModel
    /// Whether the organization's policy lets the alternative stores and microG be installed.
    var allowed = true

    var body: some View {
        Section(heading: T("Foundation_Header")) {
            Note(text: T("Foundation_Description"))
            rows(vm.foundations)
        }
        .task { await vm.load() }
        Section(heading: T("AltStoresHeader.Text")) {
            Note(text: T("AltStoresCard.Description"))
            rows(vm.appStores)
        }
    }

    @ViewBuilder
    private func rows(_ stores: [AltStoreInfo]) -> some View {
        if !allowed {
            ManagedNote(detail: T("AltStoresNotAllowed.Text"))
        }
        ForEach(stores, id: \.id) { store in
            if store.installed {
                ButtonRow(title: store.name, detail: vm.status(store), action: T("AltStoreOpenButton.Content"),
                          enabled: vm.canOpen(store)) {
                    Task { await vm.open(store.id) }
                }
            } else {
                ButtonRow(title: store.name, detail: vm.status(store, allowed: allowed),
                          action: T("AltStoreInstallButton.Content"),
                          enabled: vm.canInstall(store, allowed: allowed), busy: vm.installing == store.id) {
                    Task { await vm.install(store.id, allowed: allowed) }
                }
            }
        }
    }
}
