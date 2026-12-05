package android.os;

/** The binder that cancels an operation in another process; declarations only. */
public interface ICancellationSignal extends IInterface {
    void cancel() throws RemoteException;
}
