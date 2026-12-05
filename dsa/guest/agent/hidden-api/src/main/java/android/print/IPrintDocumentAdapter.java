package android.print;

import android.os.Bundle;
import android.os.IBinder;
import android.os.IInterface;
import android.os.ParcelFileDescriptor;
import android.os.RemoteException;

/**
 * The binder of an app's print document adapter, as the print dialog drives it (a oneway AIDL
 * interface; the same in Android 16 and 17); declarations only.
 */
public interface IPrintDocumentAdapter extends IInterface {
    void setObserver(IPrintDocumentAdapterObserver observer) throws RemoteException;

    void start() throws RemoteException;

    void layout(PrintAttributes oldAttributes, PrintAttributes newAttributes,
            ILayoutResultCallback callback, Bundle metadata, int sequence) throws RemoteException;

    void write(PageRange[] pages, ParcelFileDescriptor fd, IWriteResultCallback callback,
            int sequence) throws RemoteException;

    void finish() throws RemoteException;

    abstract class Stub extends android.os.Binder implements IPrintDocumentAdapter {
        public static IPrintDocumentAdapter asInterface(IBinder obj) {
            throw new RuntimeException("Stub!");
        }
    }
}
